//! Actual static UI images from the current character's explicit resource scope.
//! No filename, texture-type, provider-priority or placeholder fallback.
use external_cas_assets::{Catalog, ReadLimits, ResourceKey,source_token,source_watch::ChangeEpoch};
use external_cas_fidelity::installed::SourcePin;
use external_cas_scene::{GameInstallScope,FrozenScopePolicy,EffectiveResolution};
use external_cas_source_ui::{ResolvedStaticImage, StaticImageResolver};
use image::ImageEncoder;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Clone)]
struct Cached {
    key: ResourceKey,
    payload_sha256: String,
    png: Arc<[u8]>,
}
#[derive(Default)]
pub struct IconCache {
    items: Mutex<VecDeque<Cached>>,
    epoch:Mutex<Option<Result<Option<Arc<IconEpoch>>,String>>>,
    qualified_policies:AtomicU64,
    fallback_policies:AtomicU64,
    token_unavailable:AtomicBool,
}
struct IconEpoch {policy:FrozenScopePolicy,watch:ChangeEpoch}
impl IconCache {
    fn decision(&self,scope:&GameInstallScope,catalog:&Catalog,roots:&[PathBuf],key:ResourceKey,cancel:&AtomicBool)
        ->Result<(EffectiveResolution,Option<Arc<IconEpoch>>),String> {
        if self.token_unavailable.load(Ordering::Relaxed) {
            self.fallback_policies.fetch_add(1,Ordering::Relaxed);
            return Ok((scope.prepare(catalog).map_err(|e|e.to_string())?.resolve_key(key),None));
        }
        let epoch={
            let mut stored=self.epoch.lock().map_err(|_|"Static image epoch lock failed")?;
            if stored.is_none() {
                let mut watched=vec![scope.root.clone()];watched.extend_from_slice(roots);
                match ChangeEpoch::arm(&watched,cancel) {
                    Ok(watch)=>{
                        // Arm first, then qualify. Any intervening change,
                        // notification overflow or watch error refuses reuse.
                        let result=scope.prepare(catalog).map_err(|e|e.to_string()).and_then(|policy|{
                            watch.unchanged(cancel).map_err(|e|e.to_string())?;
                            self.qualified_policies.fetch_add(1,Ordering::Relaxed);
                            Ok(Some(Arc::new(IconEpoch {policy:policy.freeze(),watch})))
                        });
                        if cancel.load(Ordering::Relaxed){return Err("Static image request cancelled".into());}
                        *stored=Some(result);
                    }
                    Err(external_cas_assets::Error::Cancelled)=>return Err("Static image request cancelled".into()),
                    // Remember unsupported/denied arming once. Preserve the
                    // existing fresh-scope behavior for subsequent requests.
                    Err(_)=>*stored=Some(Ok(None)),
                }
            }
            stored.as_ref().unwrap().clone()?
        };
        if let Some(epoch)=epoch {
            epoch.watch.unchanged(cancel).map_err(|e|format!("Static image source epoch changed; refresh installed sources: {e}"))?;
            Ok((epoch.policy.resolve_key(catalog,key),Some(epoch)))
        } else {
            self.fallback_policies.fetch_add(1,Ordering::Relaxed);
            let policy=scope.prepare(catalog).map_err(|e|e.to_string())?;
            Ok((policy.resolve_key(key),None))
        }
    }
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Static image request cancelled".into())
    } else {
        Ok(())
    }
}

fn decode_ui_dds(raw: &[u8]) -> Result<external_cas_material::texture::Texture, String> {
    // Small CAS icons also use raw pitched BGRA8, without a FourCC. Use
    // the same explicit masks/row-pitch decoder as the original GFX atlases.
    if raw.get(84..88) == Some(&[0,0,0,0]) {
        let header=external_cas_fidelity::dds::header(raw)?;
        let [width,height]=header.dimensions;
        if header.mip_levels > u32::BITS-width.max(height).leading_zeros() {
            return Err("Static image mip count exceeds its dimensions".into());
        }
        let rgba=external_cas_fidelity::dds::decode_rgba8(raw)?;
        return Ok(external_cas_material::texture::Texture{
            width,height,rgba,warnings:Vec::new()
        });
    }
    external_cas_material::texture::decode(raw)
}

pub fn resolve(
    scope: &GameInstallScope,
    catalog: &Catalog,
    cache: &IconCache,
    roots:&[PathBuf],
    instance: u64,
    cancel: &AtomicBool,
) -> Result<ResolvedStaticImage, String> {
    check(cancel)?;
    // This source profile qualifies installed DST/DDS images. Other resource
    // families require their own img:// selection contract, never a guess.
    let keys = catalog.keys_matching(0x00b2d882, None, Some(instance));
    let [key] = keys.as_slice() else {
        return Err(format!(
            "Static UI image has {} matching supported full keys in the selected scope",
            keys.len()
        ));
    };
    let (decision,epoch)=cache.decision(scope,catalog,roots,*key,cancel)?;
    let provider = decision.selected.ok_or_else(|| {
        format!(
            "Static UI image provider is unresolved: {:?}",
            decision.state
        )
    })?;
    let (index, entry) = catalog
        .provider(provider)
        .ok_or("Static UI image provider disappeared")?;
    if entry.key != *key || entry.deleted() {
        return Err("Static UI image source key changed/deleted".into());
    }
    let source_before=if cache.token_unavailable.load(Ordering::Relaxed) {None} else {match source_token::observe(&index.path,cancel) {
        Ok(token)=>Some(token),
        Err(external_cas_assets::Error::Unsupported(_))=>{
            cache.token_unavailable.store(true,Ordering::Relaxed);
            // Filesystems without USN tokens retain the previous per-image
            // scope/index/payload qualification rather than losing support.
            cache.fallback_policies.fetch_add(1,Ordering::Relaxed);
            let fresh=scope.prepare(catalog).map_err(|e|e.to_string())?.resolve_key(*key);
            if fresh.selected!=Some(provider){return Err("Static image provider changed".into());}
            None
        }
        Err(error)=>return Err(error.to_string()),
    }};
    let mut reader = index
        .reader_cancellable(cancel)
        .map_err(|e| e.to_string())?;
    let raw = reader
        .read_resource_cancellable(
            entry,
            ReadLimits {
                max_resource_bytes: 16 * 1024 * 1024,
            },
            cancel,
        )
        .map_err(|e| e.to_string())?;
    check(cancel)?;
    let digest = format!("{:x}", Sha256::digest(&raw));
    let pin = SourcePin {
        provider_path: index.path.clone(),
        key: *key,
        ordinal: entry.ordinal,
        index_sha256: format!("{:x}", hex_digest(index.index_sha256)),
        payload_sha256: digest.clone(),
    };
    let cached = {
        let mut items = cache
            .items
            .lock()
            .map_err(|_| "Static image cache lock failed")?;
        if let Some(position) = items
            .iter()
            .position(|item| item.key == *key && item.payload_sha256 == digest)
        {
            let hit = items.remove(position).unwrap();
            let png = hit.png.clone();
            items.push_back(hit);
            Some(png)
        } else {
            None
        }
    };
    let png = if let Some(png) = cached {
        png
    } else {
        if raw.get(..4) != Some(b"DDS ") || raw.len() < 128 {
            return Err(
                "Static UI image is outside the qualified DDS profile; original retained".into(),
            );
        }
        let width = u32::from_le_bytes(raw[16..20].try_into().unwrap());
        let height = u32::from_le_bytes(raw[12..16].try_into().unwrap());
        if width == 0 || height == 0 || width > 2048 || height > 2048 {
            return Err("Static UI image dimensions exceed the decoder budget".into());
        }
        let decoded = decode_ui_dds(&raw)?;
        check(cancel)?;
        if decoded.width != width || decoded.height != height || !decoded.warnings.is_empty() {
            return Err("Static UI image has unqualified decode state".into());
        }
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(
                &decoded.rgba,
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| e.to_string())?;
        check(cancel)?;
        let png: Arc<[u8]> = encoded.into();
        let mut items = cache
            .items
            .lock()
            .map_err(|_| "Static image cache lock failed")?;
        items.retain(|item| item.key != *key);
        while !items.is_empty()
            && (items.len() >= 256
                || items.iter().map(|item| item.png.len()).sum::<usize>() + png.len()
                    > 64 * 1024 * 1024)
        {
            items.pop_front();
        }
        items.push_back(Cached {
            key: *key,
            payload_sha256: digest,
            png: png.clone(),
        });
        png
    };
    check(cancel)?;
    // Fence the whole operation, including decoding/encoding and cached pixels.
    // A changed/overflowed watch can never expose the result of an old epoch.
    if let Some(before)=source_before {
        if source_token::observe(&index.path,cancel).map_err(|e|e.to_string())?!=before {
            return Err("Static image source changed during resolution".into());
        }
    }
    if let Some(epoch)=epoch {epoch.watch.unchanged(cancel).map_err(|e|format!("Static image belongs to a changed source epoch: {e}"))?;}
    Ok(ResolvedStaticImage {
        encoded_png: png,
        pins: vec![pin],
    })
}
// LowerHex over an existing SHA256 value without hashing it a second time.
struct HexDigest([u8; 32]);
fn hex_digest(value: [u8; 32]) -> HexDigest {
    HexDigest(value)
}
impl std::fmt::LowerHex for HexDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// One fixed resolver identity can be given to the actor before the verified
/// character worker publishes its read-only catalog. Old generations cannot
/// publish pixels after the user changes resource scope.
#[derive(Default)]
pub struct ScopeProxy {
    source: RwLock<Option<Arc<dyn StaticImageResolver>>>,
    generation: AtomicU64,
    pub(crate) portraits: crate::hub::source_portrait::Provider,
}
impl ScopeProxy {
    pub fn set(&self, next: Option<Arc<dyn StaticImageResolver>>) -> Result<(), String> {
        let mut current = self
            .source
            .write()
            .map_err(|_| "Static image source lock failed")?;
        let same = match (&*current, &next) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if !same {
            self.portraits.clear();
            *current = next;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
    pub fn ready(&self) -> bool {
        self.source.read().map(|s| s.is_some()).unwrap_or(false)
    }
}
impl StaticImageResolver for ScopeProxy {
    fn portrait(&self, request: external_cas_source_ui::PortraitRequest)
        -> Result<external_cas_source_ui::PortraitLease,String>{
        if !self.ready(){return Err("The character scope has closed".into())}
        self.portraits.lease(request)
    }
    fn resolve(&self, instance: u64, cancel: &AtomicBool) -> Result<ResolvedStaticImage, String> {
        let (generation, source) = {
            let source = self
                .source
                .read()
                .map_err(|_| "Static image source lock failed")?;
            (
                self.generation(),
                source
                    .clone()
                    .ok_or("Verified character image scope is not ready")?,
            )
        };
        check(cancel)?;
        let result = source.resolve(instance, cancel)?;
        check(cancel)?;
        if generation != self.generation() {
            return Err("Static image belongs to an obsolete source scope".into());
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_cas_icons_respect_alpha_pitch_and_exact_masks() {
        let mut raw=vec![0;128+2*12];
        raw[..4].copy_from_slice(b"DDS ");
        for (at,value) in [(4,124u32),(8,0x100f),(12,2),(16,2),(20,12),(28,1),
            (76,32),(80,0x41),(88,32),(92,0x00ff0000),(96,0xff00),(100,0xff),(104,0xff000000)]{
            raw[at..at+4].copy_from_slice(&value.to_le_bytes());
        }
        raw[128..].copy_from_slice(&[3,2,1,0,6,5,4,230,99,99,99,99,9,8,7,255,12,11,10,37,77,77,77,77]);
        let texture=decode_ui_dds(&raw).unwrap();
        assert_eq!(texture.rgba,[1,2,3,0,4,5,6,230,7,8,9,255,10,11,12,37]);
        assert!(decode_ui_dds(&raw[..raw.len()-1]).is_err());
        for (at,value) in [(20,4u32),(28,10),(96,0xff),(104,0),(112,0x200)]{
            let mut bad=raw.clone();
            bad[at..at+4].copy_from_slice(&value.to_le_bytes());
            assert!(decode_ui_dds(&bad).is_err());
        }
    }
    // The production watcher covers the parent of the selected root. Sibling
    // test setup must finish outside another test's monitored interval.
    static FIXTURE_LEASE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn fixture()->(PathBuf,GameInstallScope,Catalog,PathBuf) {
        // Keep the quiet-source lifetime proof away from unrelated OS Temp
        // churn. Production correctly revokes on every observed ancestor
        // change; the test must provide an owned, quiet source hierarchy.
        let workspace=PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let base=workspace.join(".local/test-fixtures/static-icons");std::fs::create_dir_all(&base).unwrap();
        let dir=base.join(format!("external-cas-icon-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));std::fs::create_dir(&dir).unwrap();let client=dir.join("Data/Client");std::fs::create_dir_all(&client).unwrap();
        std::fs::write(client.join("Resource.cfg"),b"Priority 100\nPackedFile *.package\n").unwrap();
        let simulation=dir.join("Data/Simulation");std::fs::create_dir_all(&simulation).unwrap();
        std::fs::write(simulation.join("Resource.cfg"),b"Priority 100\nPackedFile *.package\n").unwrap();
        let mut dds=vec![0u8;128];dds[..4].copy_from_slice(b"DDS ");
        for (at,value) in [(4,124u32),(8,0x81007),(12,4),(16,4),(20,8),(76,32),(80,4),(108,0x1000)] {dds[at..at+4].copy_from_slice(&value.to_le_bytes());}
        dds[84..88].copy_from_slice(b"DXT1");dds.extend_from_slice(&[0,0xf8,0xe0,7,0,0,0,0]);
        let path=client.join("icons.package");let mut package=vec![0u8;96];package[..4].copy_from_slice(b"DBPF");
        package[4..8].copy_from_slice(&2u32.to_le_bytes());package[8..12].copy_from_slice(&1u32.to_le_bytes());package[36..40].copy_from_slice(&1u32.to_le_bytes());package.extend_from_slice(&dds);
        let offset=package.len() as u32;package[64..68].copy_from_slice(&offset.to_le_bytes());
        let mut index=Vec::new();for word in [0,0x00b2d882,0,0,7,96,0x80000000|dds.len() as u32,dds.len() as u32] {index.extend_from_slice(&word.to_le_bytes());}
        index.extend_from_slice(&0u16.to_le_bytes());index.extend_from_slice(&1u16.to_le_bytes());package[44..48].copy_from_slice(&(index.len() as u32).to_le_bytes());package.extend(index);std::fs::write(&path,package).unwrap();
        let scope=GameInstallScope::discover(&dir).unwrap();let catalog=Catalog::scan_roots(&scope.package_paths(),&AtomicBool::new(false),|_|{}).unwrap();
        (dir,scope,catalog,path)
    }
    #[test]
    fn qualified_icon_epoch_reuses_policy_but_rechecks_actual_bytes_and_rejects_changes() {
        let _lease = FIXTURE_LEASE.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir,scope,catalog,path)=fixture();let cache=IconCache::default();let cancel=AtomicBool::new(false);
        assert!(resolve(&scope,&catalog,&cache,&[],7,&AtomicBool::new(true)).is_err());
        let first=resolve(&scope,&catalog,&cache,&[],7,&cancel).unwrap();
        let second=resolve(&scope,&catalog,&cache,&[],7,&cancel).unwrap();
        assert!(Arc::ptr_eq(&first.encoded_png,&second.encoded_png));assert_eq!(first.pins,second.pins);
        assert_eq!(cache.qualified_policies.load(Ordering::Relaxed),1);assert_eq!(cache.fallback_policies.load(Ordering::Relaxed),0);
        let time=std::fs::metadata(&path).unwrap().modified().unwrap();let mut bytes=std::fs::read(&path).unwrap();bytes[224]^=1;std::fs::write(&path,bytes).unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
        assert!(resolve(&scope,&catalog,&cache,&[],7,&cancel).is_err());
    }
    #[test]
    fn icon_epoch_survives_first_resolver_thread_exit_and_reuses_verified_pixels() {
        let _lease = FIXTURE_LEASE.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir,scope,catalog,path)=fixture();
        let scope=Arc::new(scope);let catalog=Arc::new(catalog);let cache=Arc::new(IconCache::default());
        let worker_scope=scope.clone();let worker_catalog=catalog.clone();let worker_cache=cache.clone();
        let first=std::thread::spawn(move ||resolve(&worker_scope,&worker_catalog,&worker_cache,&[],7,&AtomicBool::new(false))).join().unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let second=resolve(&scope,&catalog,&cache,&[],7,&AtomicBool::new(false)).expect("first resolver worker exit must not abort retained icon epoch");
        assert!(Arc::ptr_eq(&first.encoded_png,&second.encoded_png));assert_eq!(first.pins,second.pins);assert_eq!(cache.qualified_policies.load(Ordering::Relaxed),1);
        std::fs::write(path.parent().unwrap().join("Resource.cfg"),b"Priority 200\nPackedFile *.package\n").unwrap();
        assert!(resolve(&scope,&catalog,&cache,&[],7,&AtomicBool::new(false)).is_err());
    }
    #[test]
    fn new_provider_and_config_mutations_revoke_qualified_icon_policy() {
        let _lease = FIXTURE_LEASE.lock().unwrap_or_else(|e| e.into_inner());
        for changed_config in [false,true] {
            let (_dir,scope,catalog,path)=fixture();let cache=IconCache::default();let cancel=AtomicBool::new(false);
            resolve(&scope,&catalog,&cache,&[],7,&cancel).unwrap();
            if changed_config {std::fs::write(path.parent().unwrap().join("Resource.cfg"),b"Priority 200\nPackedFile *.package\n").unwrap();}
            else {std::fs::copy(&path,path.parent().unwrap().join("new-provider.package")).unwrap();}
            assert!(resolve(&scope,&catalog,&cache,&[],7,&cancel).is_err());
        }
    }
    #[test]
    fn changed_scope_cannot_publish_an_old_inflight_resolution() {
        struct Blocking {
            entered: std::sync::Barrier,
            release: std::sync::Barrier,
        }
        impl StaticImageResolver for Blocking {
            fn resolve(&self, _: u64, _: &AtomicBool) -> Result<ResolvedStaticImage, String> {
                self.entered.wait();
                self.release.wait();
                Ok(ResolvedStaticImage {
                    encoded_png: Arc::from([]),
                    pins: vec![],
                })
            }
        }
        let source = Arc::new(Blocking {
            entered: std::sync::Barrier::new(2),
            release: std::sync::Barrier::new(2),
        });
        let proxy = Arc::new(ScopeProxy::default());
        proxy.set(Some(source.clone())).unwrap();
        let worker = proxy.clone();
        let task = std::thread::spawn(move || worker.resolve(7, &AtomicBool::new(false)));
        source.entered.wait();
        proxy.set(None).unwrap();
        source.release.wait();
        assert!(
            task.join()
                .unwrap()
                .err()
                .expect("obsolete scope refused")
                .contains("obsolete")
        );
        assert!(proxy.resolve(7, &AtomicBool::new(false)).is_err());
    }
    #[test]
    #[ignore = "requires explicit local installation and a private failure report"]
    fn replay_refused_static_images_against_selected_packages() {
        let root=PathBuf::from(std::env::var_os("EXTERNAL_CAS_ICON_GAME_ROOT").unwrap());
        let path=PathBuf::from(std::env::var_os("EXTERNAL_CAS_REFUSED_IMAGE_REPORT").unwrap());
        assert!(path.is_file() && path.metadata().unwrap().len()<64*1024*1024);
        let report:serde_json::Value=serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let refused=report["source_ui_runtime"]["runtime"]["image_refusals"].as_array().unwrap();
        let instances=refused.iter().filter_map(|item|{
            let (url,_)=item.as_str()?.strip_prefix("static image ")?.split_once(": ")?;
            Some(external_cas_source_ui::StaticImageRequest::parse(url).ok()?.instance)
        }).collect::<std::collections::BTreeSet<_>>();
        assert!(!instances.is_empty() && instances.len()<=256);
        let cancel=AtomicBool::new(false);
        let scope=GameInstallScope::discover(&root).unwrap();
        let catalog=Catalog::scan_roots(&scope.package_paths(),&cancel,|_|{}).unwrap();
        let policy=scope.prepare(&catalog).unwrap();
        let cache=IconCache::default();
        let mut failed=Vec::new();
        for instance in instances {
            let keys=catalog.keys_matching(0x00b2d882,None,Some(instance));
            assert_eq!(keys.len(),1);
            let provider=policy.resolve_key(keys[0]).selected.unwrap();
            let (index,entry)=catalog.provider(provider).unwrap();
            let raw=index.read_resource(entry,ReadLimits{max_resource_bytes:16*1024*1024}).unwrap();
            let word=|at:usize|u32::from_le_bytes(raw[at..at+4].try_into().unwrap());
            let result=resolve(&scope,&catalog,&cache,&[],instance,&cancel);
            println!("ICON {instance:016x} {}x{} flags={:x} pitch={} pf={:x} cc={:08x} bpp={} masks={:08x},{:08x},{:08x},{:08x} mips={} len={} sha={:x} success={}",
                word(16),word(12),word(8),word(20),word(80),word(84),word(88),word(92),word(96),word(100),word(104),
                word(28),raw.len(),Sha256::digest(&raw),result.is_ok());
            let image=match result{Ok(img)=>img,Err(error)=>{failed.push((instance,error));continue}};
            let png=image::load_from_memory_with_format(&image.encoded_png,image::ImageFormat::Png).unwrap();
            assert_eq!((png.width(),png.height()),(word(16),word(12)));
            assert_eq!(image.pins.len(),1);
            assert_eq!(image.pins[0].payload_sha256,format!("{:x}",Sha256::digest(&raw)));
            let cached=resolve(&scope,&catalog,&cache,&[],instance,&cancel).unwrap();
            assert!(Arc::ptr_eq(&image.encoded_png,&cached.encoded_png));
            if word(80)==0x41 && word(88)==32 {
                for (x,y,color) in png.to_rgba8().enumerate_pixels(){
                    let at=128+(word(20)*y+x*4) as usize;
                    for (index,field) in [92,96,100,104].into_iter().enumerate(){
                        let mask=word(field);
                        assert_eq!(color.0[index],((word(at)&mask)>>mask.trailing_zeros()) as u8);
                    }
                }
            }
        }
        assert!(failed.is_empty(),"{failed:?}");
    }
    #[test]
    #[ignore = "requires explicit authorized private provider, instance and output directory"]
    fn actual_static_icon_uses_exact_scoped_source_and_retains_pins() {
        let game = std::env::var_os("EXTERNAL_CAS_ICON_GAME_ROOT").expect("explicit installation");
        let provider = std::env::var_os("EXTERNAL_CAS_ICON_PROVIDER").expect("explicit provider");
        let instance = std::env::var("EXTERNAL_CAS_ICON_INSTANCE").expect("explicit hex instance");
        let output = std::path::PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_ICON_OUTPUT")
                .expect("exclusive private output directory"),
        );
        std::fs::create_dir(&output).unwrap();
        let cancel = AtomicBool::new(false);
        let scope = GameInstallScope::discover(&std::path::PathBuf::from(game)).unwrap();
        let full_scope=std::env::var_os("EXTERNAL_CAS_ICON_CACHE_DB");
        let catalog = if let Some(db)=&full_scope {
            external_cas_catalog_cache::CatalogCache::open(db).unwrap().try_load_resource_catalog(&scope.package_paths(),&cancel,|_|{}).unwrap().unwrap()
        } else {Catalog::scan_roots(&[provider.into()], &cancel, |_| {}).unwrap()};
        let cache = IconCache::default();
        let instance =
            u64::from_str_radix(instance.strip_prefix("0x").unwrap_or(&instance), 16).unwrap();
        // Exercise the installed AgeGenderPane/ImageLoader decimal URI before
        // decoding the actual scoped DDS.
        let uri = format!("img://{instance}?rid=1");
        let request = external_cas_source_ui::StaticImageRequest::parse(&uri).unwrap();
        assert_eq!(request.instance, instance);
        let start=std::time::Instant::now();
        let first = resolve(&scope, &catalog, &cache, &[], request.instance, &cancel).unwrap();
        let first_ms=start.elapsed().as_secs_f64()*1000.;let start=std::time::Instant::now();
        let cached = resolve(&scope, &catalog, &cache, &[], instance, &cancel).unwrap();
        let repeated_ms=start.elapsed().as_secs_f64()*1000.;
        assert!(Arc::ptr_eq(&first.encoded_png, &cached.encoded_png));
        assert_eq!(first.pins, cached.pins);
        assert!(resolve(&scope, &catalog, &cache, &[], instance, &AtomicBool::new(true)).is_err());
        let pin = &first.pins[0];
        let index=catalog.packages.iter().find(|index|index.path==first.pins[0].provider_path).unwrap();
        let entry = index
            .entries
            .iter()
            .find(|e| e.ordinal == pin.ordinal)
            .unwrap();
        let raw = index
            .read_resource(entry, ReadLimits::default())
            .unwrap();
        let comparison = external_cas_material::texture::unshuffle_dst(&raw)
            .unwrap()
            .unwrap_or(raw);
        std::fs::write(output.join("source.dds"), comparison).unwrap();
        std::fs::write(output.join("actual.png"), &first.encoded_png).unwrap();
        std::fs::write(output.join("receipt.json"),serde_json::to_vec_pretty(&serde_json::json!({"pins":first.pins,"cache_reuses_verified_pixels":true,"cancelled_request_refused":true,"explicit_provider_only":full_scope.is_none(),"whole_game_provider_precedence_qualified":full_scope.is_some(),"game_contacted":false,"full_scope_qualifications":cache.qualified_policies.load(Ordering::Relaxed),"fallback_qualifications":cache.fallback_policies.load(Ordering::Relaxed),"first_resolution_ms":first_ms,"repeated_resolution_ms":repeated_ms,"component_only":true,"whole_app_startup_claim":false})).unwrap()).unwrap();
    }
}
