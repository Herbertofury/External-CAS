//! Read-only portrait decoding for existing Tray images and save covers.
//! File and codec work belongs on a worker, before uploading an egui texture.

use eframe::egui::ColorImage;
use external_cas_assets::thumbnail_decode::decode_thumbnail;
use external_cas_assets::{PackageIndex, ReadLimits, ResourceEntry, ResourceKey};
use external_cas_tray::saves::{SAVE_GAME_DATA, SaveDocument, SaveId};
use external_cas_tray::{
    DocumentSummary, HouseholdSummary, MetadataSummary, SimMetadata, TrayDocument, TrayKind,
    TrayName, TrayProject,
};
use image::{RgbaImage, imageops};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{cell::OnceCell, fs, io::Read, path::Path, sync::atomic::AtomicBool};

const MAX_SIDE: u32 = 256;
const PORTRAIT_LIMIT: ReadLimits = ReadLimits {
    max_resource_bytes: 16 * 1024 * 1024,
};
const LOCAL_INDEX_LIMIT: u64 = 64 * 1024;
const LOCAL_PORTRAIT_DIRECTORY: &str = "portraits";
// The main-menu household cover, in the save's exact default namespace.
const SAVE_COVER: ResourceKey = ResourceKey::new(0x14, 0, 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortraitIssue {
    UnlinkedMetadata,
    AmbiguousIdentity,
    MissingPortrait,
    AmbiguousPortrait,
    UnsupportedContainer,
    UnsupportedImage,
}

/// Portraits in native household Sim order. Call on a background worker.
pub fn project_portraits(project: &TrayProject) -> Vec<Option<ColorImage>> {
    inspect_project_portraits(project)
        .into_iter()
        .map(Result::ok)
        .collect()
}

/// As `project_portraits`, with the reason for each unavailable image.
pub fn inspect_project_portraits(project: &TrayProject) -> Vec<Result<ColorImage, PortraitIssue>> {
    let Some(household) = project.household() else {
        return Vec::new();
    };
    let tray = household_sources(project).filter(|tray| valid_membership(household, tray.metadata));
    let portraits: Vec<_> = tray_portraits(project, TrayKind::SimPortrait).collect();
    let local = OnceCell::new();
    household
        .sims
        .iter()
        .map(|sim| {
            let instance = tray
                .as_ref()
                .ok_or(PortraitIssue::UnlinkedMetadata)
                .and_then(|sources| {
                    metadata_sim_instance(sim, &household.sims, &sources.metadata.sims)
                });
            let native = instance.and_then(|instance| tray_sim_portrait(&portraits, instance));
            let issue = match native {
                Ok(image) => return Ok(image),
                Err(issue) => issue,
            };
            if household.sims.len() == 1
                && matches!(
                    issue,
                    PortraitIssue::MissingPortrait
                        | PortraitIssue::UnsupportedContainer
                        | PortraitIssue::UnsupportedImage
                )
                && let Some(image) = project_household_portrait(project)
            {
                return Ok(image);
            }
            local
                .get_or_init(|| project_local_index(project))
                .as_ref()
                .and_then(|index| {
                    local_project_portrait(&project.directory, index, &household.sims, sim)
                })
                .ok_or(issue)
        })
        .collect()
}

fn tray_sim_portrait(
    portraits: &[(&TrayDocument, TrayName)],
    instance: u64,
) -> Result<ColorImage, PortraitIssue> {
    let mut matches = portraits
        .iter()
        .filter(|(_, name)| name.instance == instance);
    let (document, _) = matches.next().ok_or(PortraitIssue::MissingPortrait)?;
    if matches.any(|(other, _)| other.bytes() != document.bytes()) {
        return Err(PortraitIssue::AmbiguousPortrait);
    }
    let bytes = document.bytes();
    if !is_plain_image(bytes) {
        return Err(PortraitIssue::UnsupportedContainer);
    }
    decode_image(bytes).ok_or(PortraitIssue::UnsupportedImage)
}

/// Existing household cover from a correctly associated plain Tray image.
pub fn project_household_portrait(project: &TrayProject) -> Option<ColorImage> {
    let tray = household_sources(project)?;
    let mut best: Option<(u64, [u8; 32], ColorImage)> = None;
    let mut ambiguous = false;
    for (document, name) in tray_portraits(project, TrayKind::HouseholdPortrait) {
        if name.instance != tray.instance {
            continue;
        }
        let Some(decoded) = decode_with_source_size(document.bytes()) else {
            continue;
        };
        let (image, pixels) = decoded;
        let hash: [u8; 32] = Sha256::digest(document.bytes()).into();
        match &best {
            Some((old_pixels, old_hash, _)) if *old_pixels == pixels => {
                ambiguous |= old_hash != &hash;
            }
            Some((old_pixels, _, _)) if *old_pixels > pixels => {}
            _ => {
                best = Some((pixels, hash, image));
                ambiguous = false;
            }
        }
    }
    if ambiguous {
        return None;
    }
    best.map(|(_, _, image)| image)
}

/// Existing main-menu save cover. A save cover alone gives no Sim identity.
pub fn save_cover(source: &Path) -> Option<ColorImage> {
    let index = open_save_index(source)?;
    let entry = unique_cover(&index)?;
    let bytes = index.read_resource(entry, PORTRAIT_LIMIT).ok()?;
    decode_image(&bytes)
}

/// The real stored cover can serve as a Sim portrait only when its last-played
/// household has exactly one member and both native membership records agree.
pub fn save_portrait(source: &Path, sim_id: u64) -> Option<ColorImage> {
    let save = SaveDocument::open(source).ok()?;
    if singleton_cover_member(&save)? != SaveId(sim_id) {
        return None;
    }
    revision_checked_cover(source, &save.summary().revision)
}

/// Reuse an open save when building a complete library page on one worker.
pub fn singleton_save_portrait(source: &Path, save: &SaveDocument) -> Option<(SaveId, ColorImage)> {
    let member = singleton_cover_member(save)?;
    revision_checked_cover(source, &save.summary().revision).map(|image| (member, image))
}

fn singleton_cover_member(save: &SaveDocument) -> Option<SaveId> {
    let summary = save.summary();
    let household_id = summary.slot.as_ref()?.active_household_id?;
    let household = summary
        .households
        .iter()
        .find(|item| item.id == household_id)?;
    let [member] = household.sim_ids.as_slice() else {
        return None;
    };
    if member.0 == 0 {
        return None;
    }
    let mut linked = summary
        .sims
        .iter()
        .filter(|sim| sim.household_id == Some(household_id));
    if linked.next()?.id != *member || linked.next().is_some() {
        return None;
    }
    Some(*member)
}

fn revision_checked_cover(source: &Path, revision: &str) -> Option<ColorImage> {
    let index = open_save_index(source)?;
    let entry = unique_cover(&index)?;
    let mut reader = index.reader().ok()?;
    let cancel = AtomicBool::new(false);
    let observed = reader.package_sha256(&cancel).ok()?;
    if !matches_revision(&observed, revision) {
        return None;
    }
    let bytes = reader.read_resource(entry, PORTRAIT_LIMIT).ok()?;
    decode_image(&bytes)
}

fn open_save_index(source: &Path) -> Option<PackageIndex> {
    let metadata = fs::symlink_metadata(source).ok()?;
    if !metadata.is_file() || linked_path(&metadata) {
        return None;
    }
    let index = PackageIndex::open(source).ok()?;
    let mut resources = index
        .entries
        .validated()
        .ok()?
        .iter()
        .filter(|entry| entry.key.type_id == SAVE_GAME_DATA && !entry.deleted());
    resources.next()?;
    if resources.next().is_some() {
        return None;
    }
    Some(index)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPortraitIndex {
    schema: u32,
    project_revision: String,
    portraits: Vec<LocalPortrait>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPortrait {
    sim_id: String,
    sim_revision: String,
    image_sha256: String,
    format: LocalFormat,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LocalFormat {
    Png,
    Jpeg,
}

impl LocalFormat {
    fn filename(&self, id: SaveId) -> String {
        match self {
            Self::Png => format!("{id}.png"),
            Self::Jpeg => format!("{id}.jpg"),
        }
    }

    fn matches(&self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => bytes.starts_with(b"\xff\xd8"),
        }
    }
}

fn project_local_index(project: &TrayProject) -> Option<LocalPortraitIndex> {
    let bytes = read_local_file(&project.directory, "index.json", LOCAL_INDEX_LIMIT)?;
    let index: LocalPortraitIndex = serde_json::from_slice(&bytes).ok()?;
    (index.schema == 1 && index.project_revision == project.manifest_sha256()).then_some(index)
}

fn local_project_portrait(
    directory: &Path,
    index: &LocalPortraitIndex,
    household: &[SimMetadata],
    sim: &SimMetadata,
) -> Option<ColorImage> {
    let id = sim.sim_id.filter(|id| *id != 0).map(SaveId)?;
    if household
        .iter()
        .filter(|item| item.sim_id == sim.sim_id)
        .count()
        != 1
    {
        return None;
    }
    let id_text = id.to_string();
    let mut entries = index.portraits.iter().filter(|entry| entry.sim_id == id_text);
    let entry = entries.next()?;
    if entries.next().is_some() || entry.sim_revision != sim.native_sha256 {
        return None;
    }
    let bytes = read_local_file(
        directory,
        &entry.format.filename(id),
        PORTRAIT_LIMIT.max_resource_bytes,
    )?;
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    if !entry.format.matches(&bytes) || !matches_revision(&digest, &entry.image_sha256) {
        return None;
    }
    decode_image(&bytes)
}

fn read_local_file(directory: &Path, filename: &str, limit: u64) -> Option<Vec<u8>> {
    let base = fs::canonicalize(directory).ok()?;
    let meta = fs::symlink_metadata(directory).ok()?;
    if base != directory || !meta.is_dir() || linked_path(&meta) {
        return None;
    }
    let folder = base.join(LOCAL_PORTRAIT_DIRECTORY);
    let meta = fs::symlink_metadata(&folder).ok()?;
    if !meta.is_dir() || linked_path(&meta) || fs::canonicalize(&folder).ok()? != folder {
        return None;
    }
    let path = folder.join(filename);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file()
        || linked_path(&meta)
        || meta.len() > limit
        || fs::canonicalize(&path).ok()? != path
    {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit && fs::canonicalize(&path).ok()? == path).then_some(bytes)
}

fn linked_path(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn is_plain_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xff\xd8") || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

fn unique_cover(index: &PackageIndex) -> Option<&ResourceEntry> {
    let mut covers = index
        .entries
        .validated()
        .ok()?
        .iter()
        .filter(|entry| entry.key == SAVE_COVER && !entry.deleted());
    let cover = covers.next()?;
    covers.next().is_none().then_some(cover)
}

fn matches_revision(actual: &[u8; 32], expected: &str) -> bool {
    expected.len() == 64
        && actual
            .iter()
            .zip(expected.as_bytes().chunks_exact(2))
            .all(|(byte, digits)| {
                let decode = |digit| match digit {
                    b'0'..=b'9' => Some(digit - b'0'),
                    b'a'..=b'f' => Some(digit - b'a' + 10),
                    _ => None,
                };
                decode(digits[0]) == Some(byte >> 4) && decode(digits[1]) == Some(byte & 0xf)
            })
}

struct HouseholdSources<'a> {
    instance: u64,
    metadata: &'a MetadataSummary,
}

fn household_sources(project: &TrayProject) -> Option<HouseholdSources<'_>> {
    let mut households = project.documents.iter().filter_map(|document| {
        if let DocumentSummary::Household(summary) = &document.summary {
            Some((document, summary))
        } else {
            None
        }
    });
    let (household_doc, _) = households.next()?;
    if households.next().is_some() {
        return None;
    }
    let household_file = TrayName::parse(&household_doc.filename).ok()?;
    let mut metadata_documents = project
        .documents
        .iter()
        .filter(|doc| doc.filename == project.manifest.metadata_filename);
    let metadata_doc = metadata_documents.next()?;
    if metadata_documents.next().is_some() {
        return None;
    }
    let metadata_file = TrayName::parse(&metadata_doc.filename).ok()?;
    let DocumentSummary::Metadata(metadata) = &metadata_doc.summary else {
        return None;
    };
    let instance = metadata.tray_id?;
    if household_file.kind != TrayKind::Household
        || metadata_file.kind != TrayKind::Metadata
        || metadata_file.instance != instance
        || household_file.instance != instance
    {
        return None;
    }
    if !metadata.has_household_metadata {
        return None;
    }
    Some(HouseholdSources { instance, metadata })
}

fn valid_membership(household: &HouseholdSummary, metadata: &MetadataSummary) -> bool {
    metadata.has_household_metadata
        && metadata.sims.len() == household.sims.len()
        && metadata
            .declared_family_size
            .is_none_or(|size| size == household.sims.len() as u64)
}

fn tray_portraits(
    project: &TrayProject,
    kind: TrayKind,
) -> impl Iterator<Item = (&TrayDocument, TrayName)> {
    project.documents.iter().filter_map(move |document| {
        let name = TrayName::parse(&document.filename).ok()?;
        (name.kind == kind && matches!(document.summary, DocumentSummary::Portrait { .. }))
            .then_some((document, name))
    })
}

fn metadata_sim_instance(
    native: &SimMetadata,
    household: &[SimMetadata],
    metadata: &[SimMetadata],
) -> Result<u64, PortraitIssue> {
    // Native Sim IDs and Gallery metadata portrait instances are independent.
    // A single exact demographic/name match in each inventory pins the bridge.
    if (native.first_name.is_empty() && native.last_name.is_empty())
        || native.gender.is_none()
        || native.age.is_none()
    {
        return Err(PortraitIssue::UnlinkedMetadata);
    }
    let matches = |item: &&SimMetadata| {
        item.first_name == native.first_name
            && item.last_name == native.last_name
            && item.gender == native.gender
            && item.age == native.age
    };
    if household.iter().filter(matches).count() != 1 {
        return Err(PortraitIssue::AmbiguousIdentity);
    }
    let mut people = metadata.iter().filter(matches);
    let person = people.next().ok_or(PortraitIssue::UnlinkedMetadata)?;
    if people.next().is_some() {
        return Err(PortraitIssue::AmbiguousIdentity);
    }
    let instance = person
        .sim_id
        .filter(|id| *id != 0)
        .ok_or(PortraitIssue::UnlinkedMetadata)?;
    if metadata
        .iter()
        .filter(|item| item.sim_id == Some(instance))
        .count()
        != 1
    {
        return Err(PortraitIssue::AmbiguousIdentity);
    }
    Ok(instance)
}

fn decode_image(bytes: &[u8]) -> Option<ColorImage> {
    decode_with_source_size(bytes).map(|(image, _)| image)
}

fn decode_with_source_size(bytes: &[u8]) -> Option<(ColorImage, u64)> {
    let decoded = decode_thumbnail(bytes, PORTRAIT_LIMIT, &AtomicBool::new(false)).ok()?;
    let [width, height] = [decoded.width, decoded.height];
    let pixels = u64::from(width) * u64::from(height);
    let longest = width.max(height);
    if longest <= MAX_SIDE {
        return Some((
            ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &decoded.rgba),
            pixels,
        ));
    }
    let scaled = |side: u32| {
        ((u64::from(side) * u64::from(MAX_SIDE) + u64::from(longest) / 2) / u64::from(longest))
            .max(1) as u32
    };
    let mut source = RgbaImage::from_raw(width, height, decoded.rgba)?;
    for pixel in source.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    let [width, height] = [scaled(width), scaled(height)];
    let mut image = imageops::resize(&source, width, height, imageops::FilterType::Lanczos3);
    // Constrain filter overshoot to the premultiplied-alpha representation.
    for pixel in image.pixels_mut() {
        let alpha = pixel[3];
        for channel in &mut pixel.0[..3] {
            *channel = (*channel).min(alpha);
        }
    }
    Some((
        ColorImage::from_rgba_premultiplied([width as usize, height as usize], image.as_raw()),
        pixels,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{
        ExtendedColorType, ImageEncoder,
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const HOUSE: &str = "0x00000000!0x000000000000004d.householdbinary";
    const META: &str = "0x00000001!0x000000000000004d.trayitem";
    const SGI: &str = "0x00000013!0x0000000000000063.sgi";
    const HHI: &str = "0x00000002!0x000000000000004d.hhi";

    struct PortraitFixture(PathBuf);

    impl PortraitFixture {
        fn new(household_image: &[u8]) -> (Self, TrayProject) {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let tests =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/portrait-qualification");
            fs::create_dir_all(&tests).unwrap();
            let root = fs::canonicalize(tests).unwrap().join(format!(
                "synthetic-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).unwrap();
            let fixture = Self(root);
            let library = fixture.0.join("tray");
            fs::create_dir(&library).unwrap();
            let sim = [
                [vec![9], 42_u64.to_le_bytes().to_vec()].concat(),
                blob(5, b"Dara"),
                blob(6, b"Vale"),
                integer(7, 4096),
                integer(8, 32),
            ]
            .concat();
            let account = [integer(1, 1), blob(6, &sim)].concat();
            let family = blob(1, &account);
            let mut household = 1_u32.to_le_bytes().to_vec();
            household.extend((family.len() as u32 + 4).to_le_bytes());
            household.extend(family);
            fs::write(library.join(HOUSE), household).unwrap();

            let gallery_sim = [
                blob(3, b"Dara"),
                blob(4, b"Vale"),
                integer(5, 99),
                integer(6, 4096),
                integer(9, 32),
            ]
            .concat();
            let gallery_family = [integer(1, 1), blob(2, &gallery_sim)].concat();
            let summary = [integer(1, 77), blob(10, &blob(2, &gallery_family))].concat();
            let mut metadata = 1_u32.to_le_bytes().to_vec();
            metadata.extend((summary.len() as u32).to_le_bytes());
            metadata.extend(summary);
            fs::write(library.join(META), metadata).unwrap();
            fs::write(library.join(SGI), b"opaque container fixture").unwrap();
            fs::write(library.join(HHI), household_image).unwrap();
            let mut tray = external_cas_tray::scan_library(&library).unwrap();
            assert_eq!(tray.groups.len(), 1);
            let project = external_cas_tray::create_project(
                &tray.groups.remove(0),
                &fixture.0.join("project"),
            )
            .unwrap();
            (fixture, project)
        }
    }

    impl Drop for PortraitFixture {
        fn drop(&mut self) {
            for entry in [HOUSE, META, SGI, HHI] {
                let _ = fs::remove_file(self.0.join("tray").join(entry));
                let _ = fs::remove_file(self.0.join("project/native").join(entry));
            }
            for entry in ["index.json", "0x000000000000002a.png"] {
                let _ = fs::remove_file(self.0.join("project/portraits").join(entry));
            }
            let _ = fs::remove_file(self.0.join("project/ExternalCasProject.json"));
            for entry in ["tray", "project/portraits", "project/native", "project"] {
                let _ = fs::remove_dir(self.0.join(entry));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn varint(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value > 127 {
            bytes.push(value as u8 | 128);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    fn integer(tag: u64, value: u64) -> Vec<u8> {
        [varint(tag << 3), varint(value)].concat()
    }

    fn blob(tag: u64, bytes: &[u8]) -> Vec<u8> {
        [
            varint(tag << 3 | 2),
            varint(bytes.len() as u64),
            bytes.to_vec(),
        ]
        .concat()
    }

    fn png(data: &[u8], width: u32, height: u32, color: ExtendedColorType) -> Vec<u8> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(data, width, height, color)
            .unwrap();
        bytes
    }

    #[test]
    fn alpha_planes_survive_and_large_images_are_bounded() {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode(&[250, 40, 20, 250, 40, 20], 2, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let mask = png(&[0, 255], 2, 1, ExtendedColorType::L8);
        assert_eq!(&jpeg[..6], &[0xff, 0xd8, 0xff, 0xe0, 0, 16]);
        let mut native = jpeg[..20].to_vec();
        native.extend([0xff, 0xe0]);
        native.extend(((mask.len() + 10) as u16).to_be_bytes());
        native.extend(b"ALFA");
        native.extend((mask.len() as u32).to_be_bytes());
        native.extend(mask);
        native.extend(&jpeg[20..]);
        let image = decode_image(&native).unwrap();
        assert_eq!(image.size, [2, 1]);
        assert_eq!(
            image
                .pixels
                .iter()
                .map(|pixel| pixel.a())
                .collect::<Vec<_>>(),
            [0, 255]
        );

        let pixels = [255, 120, 13, 128].repeat(640 * 320);
        let large = png(&pixels, 640, 320, ExtendedColorType::Rgba8);
        let image = decode_image(&large).unwrap();
        assert_eq!(image.size, [256, 128]);
        assert!(
            image
                .pixels
                .iter()
                .all(|pixel| pixel.a() == 128 && pixel.r() <= pixel.a())
        );
    }

    #[test]
    fn association_keeps_id_namespaces_separate_and_refuses_ambiguity() {
        let native = SimMetadata {
            sim_id: Some(42),
            first_name: "Dara".into(),
            last_name: "Vale".into(),
            gender: Some(4096),
            age: Some(32),
            ..Default::default()
        };
        let metadata = SimMetadata {
            sim_id: Some(99),
            ..native.clone()
        };
        assert_eq!(
            metadata_sim_instance(&native, &[native.clone()], &[metadata.clone()]),
            Ok(99)
        );
        assert_eq!(
            metadata_sim_instance(
                &native,
                &[native.clone(), native.clone()],
                &[metadata.clone()]
            ),
            Err(PortraitIssue::AmbiguousIdentity),
        );
        let wrong = SimMetadata {
            age: Some(64),
            ..metadata.clone()
        };
        assert_eq!(
            metadata_sim_instance(&native, &[native.clone()], &[wrong]),
            Err(PortraitIssue::UnlinkedMetadata),
        );
        let other = SimMetadata {
            first_name: "Ali".into(),
            ..metadata.clone()
        };
        assert_eq!(
            metadata_sim_instance(&native, &[native.clone()], &[metadata, other]),
            Err(PortraitIssue::AmbiguousIdentity),
        );
        assert!(decode_image(b"unsupported native portrait").is_none());
    }

    #[test]
    fn plaintext_household_portrait_requires_a_single_matched_member() {
        let picture = png(&[50, 100, 150, 255], 1, 1, ExtendedColorType::Rgba8);
        let (_fixture, project) = PortraitFixture::new(&picture);
        let image = project_portraits(&project).remove(0).unwrap();
        assert_eq!(image.pixels[0].to_array(), [50, 100, 150, 255]);
        let directory = project.directory.clone();
        let mut unlinked = project.clone();
        let metadata = unlinked
            .documents
            .iter_mut()
            .find_map(|document| {
                if let DocumentSummary::Metadata(metadata) = &mut document.summary {
                    Some(metadata)
                } else {
                    None
                }
            })
            .unwrap();
        metadata.sims[0].gender = Some(1);
        assert!(matches!(
            inspect_project_portraits(&unlinked).remove(0),
            Err(PortraitIssue::UnlinkedMetadata)
        ));
        assert!(project_household_portrait(&unlinked).is_some());
        assert_eq!(
            external_cas_tray::reopen_project(&directory)
                .unwrap()
                .manifest_sha256(),
            project.manifest_sha256()
        );
    }

    #[test]
    fn explicit_local_attachment_checks_project_sim_and_image_pins() {
        let (_fixture, project) = PortraitFixture::new(b"opaque household fixture");
        assert!(matches!(
            inspect_project_portraits(&project).remove(0),
            Err(PortraitIssue::UnsupportedContainer)
        ));
        let image = png(&[60, 120, 180, 255], 1, 1, ExtendedColorType::Rgba8);
        let local = project.directory.join(LOCAL_PORTRAIT_DIRECTORY);
        fs::create_dir(&local).unwrap();
        fs::write(local.join("0x000000000000002a.png"), &image).unwrap();
        let sim = &project.household().unwrap().sims[0];
        let index = |project_revision: &str, sim_revision: &str, image_sha256: &str| {
            serde_json::json!({
                "schema": 1,
                "project_revision": project_revision,
                "portraits": [{
                    "sim_id": "0x000000000000002a",
                    "sim_revision": sim_revision,
                    "image_sha256": image_sha256,
                    "format": "png"
                }]
            })
        };
        let image_revision = external_cas_tray::sha256(&image);
        let valid = index(
            project.manifest_sha256(),
            &sim.native_sha256,
            &image_revision,
        );
        let file = local.join("index.json");
        for invalid in [
            index("old-project", &sim.native_sha256, &image_revision),
            index(project.manifest_sha256(), "old-sim", &image_revision),
            index(
                project.manifest_sha256(),
                &sim.native_sha256,
                "different-image",
            ),
        ] {
            fs::write(&file, serde_json::to_vec(&invalid).unwrap()).unwrap();
            assert!(project_portraits(&project).remove(0).is_none());
        }
        fs::write(&file, serde_json::to_vec(&valid).unwrap()).unwrap();
        let reopened = external_cas_tray::reopen_project(&project.directory).unwrap();
        let portrait = project_portraits(&reopened).remove(0).unwrap();
        assert_eq!(portrait.pixels[0].to_array(), [60, 120, 180, 255]);
        let mut duplicate = valid.clone();
        duplicate["portraits"]
            .as_array_mut()
            .unwrap()
            .push(valid["portraits"][0].clone());
        fs::write(&file, serde_json::to_vec(&duplicate).unwrap()).unwrap();
        assert!(project_portraits(&reopened).remove(0).is_none());
    }

    #[test]
    #[ignore = "requires selected private Tray snapshots and safe save copies"]
    fn approved_native_portrait_sources() {
        let project_roots = std::env::var_os("EXTERNAL_CAS_PORTRAIT_TRAY_PROJECTS").unwrap();
        let save_sources = std::env::var_os("EXTERNAL_CAS_PORTRAIT_SAVES").unwrap();
        for directory in std::env::split_paths(&project_roots) {
            let project = external_cas_tray::reopen_project(&directory).unwrap();
            let before = project.manifest_sha256().to_owned();
            let results = inspect_project_portraits(&project);
            assert_eq!(results.len(), project.household().unwrap().sims.len());
            assert!(
                results
                    .iter()
                    .all(|value| matches!(value, Err(PortraitIssue::UnsupportedContainer)))
            );
            assert_eq!(
                project
                    .household()
                    .unwrap()
                    .embedded_images
                    .as_ref()
                    .map(Vec::len),
                Some(0),
            );
            assert!(project_portraits(&project).iter().all(Option::is_none));
            assert!(project_household_portrait(&project).is_none());
            assert_eq!(
                external_cas_tray::reopen_project(&directory)
                    .unwrap()
                    .manifest_sha256(),
                before
            );
            println!(
                "Tray: {} exact Sim associations with unavailable image payloads",
                results.len()
            );
        }
        let mut singleton_associations = 0;
        let mut verified_covers = 0;
        for source in std::env::split_paths(&save_sources) {
            let document = SaveDocument::open(&source).unwrap();
            let summary = document.summary();
            let cover = save_cover(&source).unwrap();
            assert!(cover.size.iter().all(|side| *side <= MAX_SIDE as usize));
            assert!(cover.pixels.iter().any(|pixel| pixel.a() == 0));
            assert!(cover.pixels.iter().any(|pixel| pixel.a() == 255));
            verified_covers += 1;
            let active = summary
                .slot
                .as_ref()
                .and_then(|slot| slot.active_household_id);
            let singleton = summary
                .households
                .iter()
                .find(|household| Some(household.id) == active)
                .and_then(|household| {
                    if let [member] = household.sim_ids.as_slice() {
                        Some(*member)
                    } else {
                        None
                    }
                });
            if let Some(member) = singleton {
                let portrait = save_portrait(&source, member.0).unwrap();
                assert_eq!(portrait.pixels, cover.pixels);
                let (identity, portrait) = singleton_save_portrait(&source, &document).unwrap();
                assert_eq!(identity, member);
                assert_eq!(portrait.pixels, cover.pixels);
                singleton_associations += 1;
            }
            let other = summary
                .sims
                .iter()
                .find(|sim| Some(sim.id) != singleton)
                .unwrap();
            assert!(save_portrait(&source, other.id.0).is_none());
            assert_eq!(
                SaveDocument::open(&source).unwrap().summary().revision,
                summary.revision
            );
            println!(
                "Save: alpha cover {}×{}, exact singleton association {}",
                cover.size[0],
                cover.size[1],
                singleton.is_some()
            );
        }
        assert_eq!(verified_covers, 3);
        assert_eq!(singleton_associations, 2);
    }
}
