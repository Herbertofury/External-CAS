//! Exact, project-local Editor previews from a dedicated Sim render target.
//! Decoding, GPU readback and storage publication belong on a worker.

use crate::character_view::{Identity, Receipt};
use eframe::egui;
use external_cas_assets::{ReadLimits, thumbnail_decode::decode_thumbnail};
use image::{ExtendedColorType, ImageBuffer, ImageEncoder, Rgba, codecs::png::PngEncoder};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    sync::{atomic::AtomicBool, mpsc},
    time::Duration,
};

pub(crate) const EDITOR_PREVIEW_LABEL: &str = "Editor preview";
const FILE_NAME: &str = "editor-portraits-v1.sqlite3";
const APPLICATION_ID: i32 = 0x4543_5052;
const PAGE_SIZE: i64 = 4096;
const MAX_PAGES: i64 = 4096;
const MAX_DATABASE_BYTES: u64 = (PAGE_SIZE * MAX_PAGES) as u64;
const MAX_ENTRIES: i64 = 32;
const MAX_PNG: usize = 384 * 1024;
const TARGET_SIDE: u32 = 384;
const PREVIEW_SIDE: u32 = 256;
const GPU_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PortraitKey {
    sim_id: u64,
    source_revision: [u8; 32],
    native_revision: [u8; 32],
    everyday_index: usize,
}

impl PortraitKey {
    pub(super) fn everyday(mut self,index:usize)->Self{self.everyday_index=index; self}
    pub(crate) fn new(sim_id: u64, source_revision: &str, native_sha256: &str) -> Option<Self> {
        if sim_id == 0 {
            return None;
        }
        Some(Self {
            sim_id,
            source_revision: digest_bytes(source_revision)?,
            native_revision: digest_bytes(native_sha256)?,
            everyday_index:0,
        })
    }
}

/// Has no public pixel, file, screenshot or texture constructor. Only the
/// dedicated Sim pass may make this value and submit it to the cache.
pub(crate) struct VerifiedSimFrame {
    key: PortraitKey,
    png: Vec<u8>,
}
impl VerifiedSimFrame {
    pub(super) fn verified_image(&self, identity:&Identity) -> Result<([u8;32], &[u8]),String> {
        if !identity_matches(&self.key,identity) || self.png.len() > MAX_PNG {
            return Err("Portrait identity or image budget changed before publication.".into());
        }
        Ok((self.key.native_revision,&self.png))
    }
}

pub(crate) struct SimPortraitTarget {
    key: PortraitKey,
    identity: Identity,
    prior_render_serial: u64,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl SimPortraitTarget {
    /// Call with the receipt currently presented by Studio. The producer draws
    /// the head-and-shoulders Sim alone, with transparent clear, using the supplied view.
    pub(crate) fn begin(
        device: &wgpu::Device,
        key: PortraitKey,
        receipt: &Receipt,
        current_identity: &Identity,
        prior_render_serial: u64,
    ) -> Result<Self, String> {
        if !identity_matches(&key, current_identity)
            || receipt.identity != *current_identity
            || receipt.meshes == 0
            || receipt.triangles == 0
            || receipt.source_pins.is_empty()
            || receipt.selected_form.as_ref().is_none_or(|form| {
                current_identity.outfit_index == Some(0) && form.alternate
            })
        {
            return Err(
                "A matching rendered Sim and resolved native form receipt are required.".into(),
            );
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("External CAS isolated editor portrait"),
            size: wgpu::Extent3d {
                width: TARGET_SIDE,
                height: TARGET_SIDE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Ok(Self {
            key,
            identity: current_identity.clone(),
            prior_render_serial,
            texture,
            view,
        })
    }

    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    pub(crate) fn dimensions(&self) -> [u32; 2] {
        [TARGET_SIDE; 2]
    }

    /// Run on a worker after submitting the dedicated draw. The serial belongs
    /// to that draw, and the identity is the one that its scene actually presented.
    pub(crate) fn complete(
        self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        presented_identity: &Identity,
        render_serial: u64,
    ) -> Result<VerifiedSimFrame, String> {
        if presented_identity != &self.identity || render_serial <= self.prior_render_serial {
            return Err(
                "The portrait render changed or the dedicated frame did not complete.".into(),
            );
        }
        let row_pitch = 4 * TARGET_SIDE;
        const _: () = assert!((4 * TARGET_SIDE) % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT == 0);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("External CAS isolated portrait readback"),
            size: u64::from(row_pitch) * u64::from(TARGET_SIDE),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("External CAS editor portrait commands"),
        });
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_pitch),
                    rows_per_image: Some(TARGET_SIDE),
                },
            },
            self.texture.size(),
        );
        let submission = queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |observed| {
                let _ = send.send(observed);
            });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(GPU_TIMEOUT),
            })
            .map_err(message)?;
        receive
            .recv_timeout(GPU_TIMEOUT)
            .map_err(message)?
            .map_err(message)?;
        let bytes = buffer.slice(..).get_mapped_range().map_err(message)?;
        let png = encode_subject(TARGET_SIDE, &bytes);
        drop(bytes);
        buffer.unmap();
        Ok(VerifiedSimFrame {
            key: self.key,
            png: png?,
        })
    }
}

fn identity_matches(key: &PortraitKey, identity: &Identity) -> bool {
    identity.sim_id == key.sim_id
        && digest_bytes(&identity.native_sha256) == Some(key.native_revision)
        && identity.form.is_none()
        && identity.outfit_index.is_none_or(|i|i==key.everyday_index)
        && identity.preview_color.is_none()
}

fn encode_subject(side: u32, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let side_usize = side as usize;
    let area = side_usize * side_usize;
    if !(8..=TARGET_SIDE).contains(&side) || bytes.len() != area * 4 {
        return Err("The editor portrait surface has invalid dimensions.".into());
    }
    let corners = [0, side_usize - 1, area - side_usize, area - 1];
    let visible = bytes.chunks_exact(4).filter(|pixel| pixel[3] >= 16).count();
    if visible < area / 100
        || visible > area * 9 / 10
        || corners.iter().any(|corner| bytes[corner * 4 + 3] != 0)
    {
        return Err("The editor portrait has no isolated subject and transparent margins.".into());
    }

    // The renderer blends into an sRGB target with transparent clear. Resample
    // linearly in premultiplied space and encode ordinary straight-alpha PNG.
    let mut linear = Vec::with_capacity(bytes.len());
    for pixel in bytes.chunks_exact(4) {
        linear.extend(pixel[..3].iter().map(|channel| srgb_to_linear(*channel)));
        linear.push(f32::from(pixel[3]) / 255.);
    }
    let source = ImageBuffer::<Rgba<f32>, _>::from_raw(side, side, linear)
        .ok_or("Cannot construct the isolated portrait image.")?;
    let size = side.min(PREVIEW_SIDE);
    let scaled =
        image::imageops::resize(&source, size, size, image::imageops::FilterType::Triangle);
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for pixel in scaled.pixels() {
        let alpha = pixel[3].clamp(0., 1.);
        if alpha <= 0. {
            rgba.extend([0; 4]);
            continue;
        }
        rgba.extend(
            pixel.0[..3]
                .iter()
                .map(|channel| linear_to_srgb((channel / alpha).clamp(0., 1.))),
        );
        rgba.push((alpha * 255.).round() as u8);
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&rgba, size, size, ExtendedColorType::Rgba8)
        .map_err(message)?;
    if png.len() > MAX_PNG {
        return Err("The encoded editor portrait exceeds its cache budget.".into());
    }
    Ok(png)
}

pub(super) fn srgb_to_linear(channel: u8) -> f32 {
    let v = f32::from(channel) / 255.;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn linear_to_srgb(channel: f32) -> u8 {
    let srgb = if channel <= 0.0031308 {
        channel * 12.92
    } else {
        1.055 * channel.powf(1. / 2.4) - 0.055
    };
    (srgb * 255.).round() as u8
}

const SCHEMA: &str = "CREATE TABLE editor_previews (
    sequence INTEGER PRIMARY KEY,
    sim_id TEXT NOT NULL,
    source_revision BLOB NOT NULL CHECK(length(source_revision) = 32),
    native_revision BLOB NOT NULL CHECK(length(native_revision) = 32),
    image_sha256 BLOB NOT NULL CHECK(length(image_sha256) = 32),
    png BLOB NOT NULL,
    UNIQUE(sim_id, source_revision, native_revision)
)";

/// Fill exactly one otherwise blank hub slot. An absent cache stays absent.
pub(crate) fn load_missing(
    project_root: &Path,
    key: &PortraitKey,
    pixels: &mut Option<egui::ColorImage>,
) -> Result<bool, String> {
    if pixels.is_some() {
        return Ok(false);
    }
    let path = cache_path(project_root)?;
    let Some(identity) = cache_identity(&path)? else {
        return Ok(false);
    };
    let conn = open_cache(&path, false)?;
    verify_schema(&conn)?;
    let row: Option<([u8; 32], Vec<u8>)> = conn
        .query_row(
            "SELECT image_sha256, png FROM editor_previews
         WHERE sim_id = ?1 AND source_revision = ?2 AND native_revision = ?3
         AND typeof(png) = 'blob' AND length(png) BETWEEN 1 AND ?4",
            params![
                sim_id_text(key),
                &key.source_revision,
                &key.native_revision,
                MAX_PNG as i64
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(message)?;
    if cache_identity(&path)? != Some(identity) {
        return Err("The editor preview cache changed during lookup.".into());
    }
    let Some((hash, png)) = row else {
        return Ok(false);
    };
    if <[u8; 32]>::from(Sha256::digest(&png)) != hash || !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("The cached editor preview failed its image digest.".into());
    }
    let image = decode_thumbnail(
        &png,
        ReadLimits {
            max_resource_bytes: 512 * 1024,
        },
        &AtomicBool::new(false),
    )
    .map_err(message)?;
    if image.width != image.height || image.width > PREVIEW_SIDE {
        return Err("The cached editor preview has invalid dimensions.".into());
    }
    *pixels = Some(egui::ColorImage::from_rgba_unmultiplied(
        [image.width as usize, image.height as usize],
        &image.rgba,
    ));
    Ok(true)
}

/// Publish only verified pixels. SQLite keeps bounded eviction and concurrent
/// writes within this application-owned cache.
pub(crate) fn store_verified(project_root: &Path, frame: VerifiedSimFrame) -> Result<(), String> {
    let path = cache_path(project_root)?;
    // Opening a project directly can render its first portrait before the
    // Library has initialized the app-owned recovery directory.
    if !project_root.exists() {
        fs::create_dir_all(project_root).map_err(message)?;
        crate::storage::reject_linked_recovery_path(project_root)?;
    }
    if !project_root.is_dir() {
        return Err("The selected project cache root is unavailable.".into());
    }
    let (created, identity) = if let Some(identity) = cache_identity(&path)? {
        (false, identity)
    } else {
        let created = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => true,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
            Err(error) => return Err(message(error)),
        };
        (
            created,
            cache_identity(&path)?.ok_or("The editor preview cache disappeared.")?,
        )
    };
    let mut conn = open_cache(&path, true)?;
    let journal: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(message)?;
    if cache_identity(&path)? != Some(identity) || journal != "delete" {
        return Err("The editor preview cache identity or journal mode changed.".into());
    }
    if !created {
        verify_schema(&conn)?;
    }
    let pages: i64 = conn
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(message)?;
    if pages > MAX_PAGES {
        return Err("The editor preview cache exceeds its page budget.".into());
    }
    let max: i64 = conn
        .pragma_update_and_check(None, "max_page_count", MAX_PAGES, |row| row.get(0))
        .map_err(message)?;
    if max != MAX_PAGES {
        return Err("Cannot set the editor preview cache budget.".into());
    }
    let transaction = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(message)?;
    if created {
        if pages != 0 {
            return Err("The newly reserved editor preview cache was already populated.".into());
        }
        transaction.execute_batch(SCHEMA).map_err(message)?;
        transaction
            .pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(message)?;
        transaction
            .pragma_update(None, "user_version", 1)
            .map_err(message)?;
    }
    verify_schema(&transaction)?;
    let key = frame.key;
    let digest: [u8; 32] = Sha256::digest(&frame.png).into();
    transaction
        .execute(
            "INSERT OR REPLACE INTO editor_previews
         (sim_id, source_revision, native_revision, image_sha256, png)
         VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                sim_id_text(&key),
                key.source_revision,
                key.native_revision,
                digest,
                frame.png
            ],
        )
        .map_err(message)?;
    transaction
        .execute(
            "DELETE FROM editor_previews WHERE sequence NOT IN
         (SELECT sequence FROM editor_previews ORDER BY sequence DESC LIMIT ?1)",
            [MAX_ENTRIES],
        )
        .map_err(message)?;
    if cache_identity(&path)? != Some(identity) {
        return Err("The editor preview cache moved before publication.".into());
    }
    transaction.commit().map_err(message)
}

fn sim_id_text(key: &PortraitKey) -> String {
    format!("{:016x}", key.sim_id)
}

fn cache_path(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute() || root.components().any(|part| part == Component::ParentDir) {
        return Err("Expected an absolute editor project cache root.".into());
    }
    if root.components().any(|part| {
        matches!(part, Component::Normal(name)
        if name.to_string_lossy().eq_ignore_ascii_case("the sims 4"))
    }) {
        return Err("The editor preview cache belongs outside the game profile.".into());
    }
    crate::storage::reject_linked_recovery_path(root)?;
    Ok(root.join(FILE_NAME))
}

fn open_cache(path: &Path, writing: bool) -> Result<Connection, String> {
    let access = if writing {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(message)?;
    conn.busy_timeout(Duration::from_millis(500))
        .map_err(message)?;
    conn.pragma_update(None, "trusted_schema", false)
        .map_err(message)?;
    Ok(conn)
}

fn verify_schema(conn: &Connection) -> Result<(), String> {
    let application: i32 = conn
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(message)?;
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(message)?;
    let size: i64 = conn
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(message)?;
    if application != APPLICATION_ID || version != 1 || size != PAGE_SIZE {
        return Err("The existing file is not this version of the editor preview cache.".into());
    }
    let schema: Vec<String> = conn
        .prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL")
        .map_err(message)?
        .query_map([], |row| row.get(0))
        .map_err(message)?
        .collect::<Result<_, _>>()
        .map_err(message)?;
    if schema != [SCHEMA] {
        return Err("The editor preview cache schema changed.".into());
    }
    Ok(())
}

fn cache_identity(path: &Path) -> Result<Option<(u64, u64)>, String> {
    crate::storage::reject_linked_recovery_path(path)?;
    for sidecar in ["journal", "wal", "shm"] {
        let sidecar = path.with_file_name(format!("{FILE_NAME}-{sidecar}"));
        regular_identity(&sidecar, MAX_DATABASE_BYTES * 2)?;
    }
    regular_identity(path, MAX_DATABASE_BYTES)
}

fn regular_identity(path: &Path, max_bytes: u64) -> Result<Option<(u64, u64)>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(message(error)),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > max_bytes {
        return Err("The editor preview cache requires ordinary and bounded files.".into());
    }
    exclusive_file_identity(path, &metadata).map(Some)
}

#[cfg(unix)]
fn exclusive_file_identity(_path: &Path, metadata: &fs::Metadata) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    if metadata.nlink() != 1 {
        return Err("Editor preview cache files cannot share a hard link.".into());
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn exclusive_file_identity(path: &Path, metadata: &fs::Metadata) -> Result<(u64, u64), String> {
    use std::{
        ffi::c_void,
        os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
    };
    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        modified: [u32; 2],
        serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut c_void,
            information: *mut FileInformation,
        ) -> i32;
    }
    const REPARSE_POINT: u32 = 0x400;
    const READ_ATTRIBUTES: u32 = 0x80;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    if metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err("The editor preview cache cannot traverse a reparse point.".into());
    }
    let file = fs::OpenOptions::new()
        .access_mode(READ_ATTRIBUTES)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
        .map_err(message)?;
    let mut info = FileInformation::default();
    // The handle remains live and the buffer matches BY_HANDLE_FILE_INFORMATION.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(message(std::io::Error::last_os_error()));
    }
    if info.attributes & REPARSE_POINT != 0 || info.links != 1 {
        return Err(
            "Editor preview cache files cannot share a hard link or use a reparse point.".into(),
        );
    }
    Ok((
        u64::from(info.serial),
        (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low),
    ))
}

fn digest_bytes(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut digest = [0; 32];
    for (slot, digits) in digest.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        let nibble = |b| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        *slot = nibble(digits[0])? << 4 | nibble(digits[1])?;
    }
    Some(digest)
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let tests =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/portrait-qualification");
            fs::create_dir_all(&tests).unwrap();
            let root = fs::canonicalize(tests).unwrap().join(format!(
                "cache-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for file in [FILE_NAME, "other.sqlite3", "shared.sqlite3"] {
                let _ = fs::remove_file(self.0.join(file));
            }
            for suffix in ["journal", "wal", "shm"] {
                let _ = fs::remove_file(self.0.join(format!("{FILE_NAME}-{suffix}")));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn key(id: u64, source: u8, native: u8) -> PortraitKey {
        PortraitKey::new(
            id,
            &format!("{source:02x}").repeat(32),
            &format!("{native:02x}").repeat(32),
        )
        .unwrap()
    }

    // Unit tests exercise the cache codec on synthetic pixels. The only
    // production construction of VerifiedSimFrame is GPU target completion.
    fn encoded_test_subject() -> Vec<u8> {
        let mut bytes = vec![0; 32 * 32 * 4];
        for y in 8..24 {
            for x in 8..24 {
                let at = (y * 32 + x) * 4;
                bytes[at..at + 4].copy_from_slice(&[50, 100, 150, 255]);
            }
        }
        encode_subject(32, &bytes).unwrap()
    }

    #[test]
    fn portrait_cache_requires_exact_owner_and_fills_only_blank_slots() {
        let root = Fixture::new();
        let wanted = key(0x1234_5678_aa55_bbee, 3, 4);
        let mut pixels = None;
        assert!(!load_missing(&root.0, &wanted, &mut pixels).unwrap());
        assert!(!root.0.join(FILE_NAME).exists());
        store_verified(
            &root.0,
            VerifiedSimFrame {
                key: wanted.clone(),
                png: encoded_test_subject(),
            },
        )
        .unwrap();
        assert!(load_missing(&root.0, &wanted, &mut pixels).unwrap());
        let got = pixels.as_ref().unwrap();
        assert_eq!(got.size, [32, 32]);
        assert_eq!(got.pixels[16 * 32 + 16].to_array(), [50, 100, 150, 255]);
        let existing = egui::ColorImage::filled([1, 1], egui::Color32::RED);
        let mut present = Some(existing.clone());
        assert!(
            !load_missing(Path::new("unexpected relative path"), &wanted, &mut present).unwrap()
        );
        assert_eq!(present.unwrap().pixels, existing.pixels);
        for wrong in [
            key(wanted.sim_id + 1, 3, 4),
            key(wanted.sim_id, 0, 4),
            key(wanted.sim_id, 3, 0),
        ] {
            let mut absent = None;
            assert!(!load_missing(&root.0, &wrong, &mut absent).unwrap());
            assert!(absent.is_none());
        }
    }

    #[test]
    fn portrait_cache_rejects_unrelated_databases_corruption_and_hardlinks() {
        let root = Fixture::new();
        let path = root.0.join(FILE_NAME);
        let wanted = key(1, 2, 3);
        let frame = || VerifiedSimFrame {
            key: wanted.clone(),
            png: encoded_test_subject(),
        };
        let unrelated = Connection::open(&path).unwrap();
        unrelated.execute_batch("CREATE TABLE separate_data (value TEXT NOT NULL); INSERT INTO separate_data VALUES ('retained');").unwrap();
        drop(unrelated);
        let original = fs::read(&path).unwrap();
        assert!(store_verified(&root.0, frame()).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);

        fs::rename(&path, root.0.join("other.sqlite3")).unwrap();
        store_verified(&root.0, frame()).unwrap();
        let link = root.0.join("shared.sqlite3");
        fs::hard_link(&path, &link).unwrap();
        assert!(store_verified(&root.0, frame()).is_err());
        assert!(load_missing(&root.0, &wanted, &mut None).is_err());
        fs::remove_file(link).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute("UPDATE editor_previews SET image_sha256 = zeroblob(32)", [])
            .unwrap();
        drop(conn);
        let mut absent = None;
        assert!(load_missing(&root.0, &wanted, &mut absent).is_err());
        assert!(absent.is_none());
    }

    #[test]
    fn portrait_cache_evicts_only_its_old_preview_rows() {
        let root = Fixture::new();
        let png = encoded_test_subject();
        for id in 1..=MAX_ENTRIES as u64 + 3 {
            store_verified(
                &root.0,
                VerifiedSimFrame {
                    key: key(id, 1, 2),
                    png: png.clone(),
                },
            )
            .unwrap();
        }
        let mut pixels = None;
        assert!(!load_missing(&root.0, &key(3, 1, 2), &mut pixels).unwrap());
        assert!(load_missing(&root.0, &key(4, 1, 2), &mut pixels).unwrap());
        let path = root.0.join(FILE_NAME);
        let conn = Connection::open(&path).unwrap();
        let total: i64 = conn
            .query_row("SELECT count(*) FROM editor_previews", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, MAX_ENTRIES);
        assert!(fs::metadata(path).unwrap().len() <= MAX_DATABASE_BYTES);
    }

    #[test]
    fn portrait_capture_rejects_blank_full_frame_and_noncanonical_selection() {
        assert!(encode_subject(32, &[0; 32 * 32 * 4]).is_err());
        assert!(encode_subject(32, &[255; 32 * 32 * 4]).is_err());
        let wanted = key(22, 1, 2);
        let mut identity = Identity {
            sim_id: 22,
            native_sha256: "02".repeat(32),
            revision: 1,
            form: None,
            outfit_index: None,
            game_root: PathBuf::from("fixture"),
            roots: Vec::new(),
            diagnostic_packages: Vec::new(),
            preview_color: None,
        };
        assert!(identity_matches(&wanted, &identity));
        identity.form = Some(0);
        assert!(!identity_matches(&wanted, &identity));
        identity.form = None;
        // The producer resolves explicit base index 0 to the default Everyday outfit.
        identity.outfit_index = Some(0);
        assert!(identity_matches(&wanted, &identity));
        identity.outfit_index = Some(1);
        assert!(!identity_matches(&wanted, &identity));
        identity.outfit_index = None;
        identity.native_sha256 = "03".repeat(32);
        assert!(!identity_matches(&wanted, &identity));
        assert!(PortraitKey::new(22, &"01".repeat(32), &"AA".repeat(32)).is_none());
    }
}
