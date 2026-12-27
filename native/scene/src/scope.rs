//! Explicit numeric priorities observed in installed-game resource configs.
//! Equal-priority, unconfigured and custom-content ties remain unresolved.
use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};
const MAX_CONFIG: usize = 1024 * 1024;
#[derive(Clone, Debug)]
pub enum ScopeError {
    Io(String),
    Invalid(String),
    Changed(String),
}
impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ScopeError {}
#[derive(Clone, Debug)]
pub struct ConfigObservation {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: usize,
}
#[derive(Clone, Debug)]
pub struct PriorityRule {
    pub config_path: PathBuf,
    pub config_sha256: String,
    pub line: usize,
    pub pattern: String,
    pub priority: i32,
}
#[derive(Clone, Debug)]
pub struct PackagePriority {
    pub path: PathBuf,
    pub priority: i32,
    pub rules: Vec<PriorityRule>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeIssue {
    pub path: PathBuf,
    pub line: Option<usize>,
    pub detail: String,
    /// The condition remains unevaluated. This snapshot proves both outcomes
    /// have identical inventory only for pure local PackedFile blocks with no
    /// matching directory entries. New candidates invalidate revalidation.
    pub qualified_inert: bool,
    pub matched_paths: Vec<PathBuf>,
}
#[derive(Clone, Debug)]
pub struct GameInstallScope {
    pub root: PathBuf,
    pub observed_game_version: Option<String>,
    pub version_observation: Option<ConfigObservation>,
    pub configs: Vec<ConfigObservation>,
    pub packages: Vec<PackagePriority>,
    pub issues: Vec<ScopeIssue>,
}
#[derive(Clone, Debug)]
pub struct ScopeCoverage {
    pub configured_packages: usize,
    pub indexed_known_packages: usize,
    pub unindexed_paths: Vec<PathBuf>,
    pub unscoped_catalog_paths: Vec<PathBuf>,
    pub active_pack_entitlements_verified: bool,
    pub unqualified_config_directives: usize,
}
impl ScopeCoverage {
    pub fn configured_scope_complete(&self) -> bool {
        self.unindexed_paths.is_empty()
            && self.unscoped_catalog_paths.is_empty()
            && self.unqualified_config_directives == 0
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveState {
    Missing,
    UniqueProvider,
    UniqueHighestPriority,
    TiedHighestPriority,
    UnconfiguredProvider,
    DeletedHighestPriority,
    InvalidProvider,
}
#[derive(Clone, Debug)]
pub struct RankedProvider {
    pub provider: Provider,
    pub priority: Option<i32>,
    pub package_path: Option<PathBuf>,
    pub evidence: Vec<PriorityRule>,
    pub deleted: bool,
}
#[derive(Clone, Debug)]
pub struct EffectiveResolution {
    pub key: ResourceKey,
    pub state: EffectiveState,
    pub selected: Option<Provider>,
    pub candidates: Vec<RankedProvider>,
    pub configured_scope_complete: bool,
}
pub struct ScopePolicy<'a> {
    scope: &'a GameInstallScope,
    catalog: &'a Catalog,
    priorities: Vec<Option<&'a PackagePriority>>,
    pub coverage: ScopeCoverage,
}
#[derive(Clone, Debug)]
pub struct PolicyChoices {
    pub choices: BTreeMap<ResourceKey, Provider>,
    pub decisions: Vec<EffectiveResolution>,
    pub coverage: ScopeCoverage,
    pub observed_game_version: Option<String>,
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn plain_node(md: &fs::Metadata) -> Result<(), ScopeError> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if md.file_attributes() & 0x400 != 0 {
                return Err(ScopeError::Invalid(
                    "Reparse config/package paths are unsupported".into(),
                ));
            }
        }
        if md.file_type().is_symlink() {
            return Err(ScopeError::Invalid(
                "Linked config/package paths are unsupported".into(),
            ));
        }
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct DirectoryStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
    #[cfg(windows)]
    attributes: u32,
}
impl DirectoryStamp {
    fn from(md: &fs::Metadata) -> Self {
        Self {
            len: md.len(), modified: md.modified().ok(), created: md.created().ok(),
            #[cfg(windows)]
            attributes: {use std::os::windows::fs::MetadataExt; md.file_attributes()},
        }
    }
}
/// One inventory pass, never a cache across discover/revalidate calls. Every
/// source leaf is inspected fresh. Shared ancestor directories are checked
/// once while walking and again, fresh, before publishing the inventory.
#[derive(Default)]
struct PlainPaths { directories: BTreeMap<PathBuf, DirectoryStamp>, scope_root: Option<PathBuf> }
impl PlainPaths {
    fn same_directory(&self, path: &Path, before: &DirectoryStamp, after: &DirectoryStamp) -> bool {
        if self.scope_root.as_ref().is_some_and(|root| !path.starts_with(root)) {
            // Siblings outside the selected install may change normally. They
            // cannot alter this inventory; still check ancestor identity and
            // reparse attributes fresh before publication.
            before.created == after.created && {
                #[cfg(windows)] {before.attributes == after.attributes}
                #[cfg(not(windows))] {true}
            }
        } else { before == after }
    }
    fn check(&mut self, path: &Path) -> Result<(), ScopeError> {
        for (position, p) in path.ancestors().enumerate() {
            if p.as_os_str().is_empty() || (position != 0 && self.directories.contains_key(p)) { continue; }
            let md = fs::symlink_metadata(p).map_err(|e| ScopeError::Io(e.to_string()))?;
            plain_node(&md)?;
            if md.is_dir() {
                let stamp = DirectoryStamp::from(&md);
                if let Some(previous) = self.directories.get(p) {
                    if !self.same_directory(p, previous, &stamp) { return Err(ScopeError::Changed(format!("Directory changed during inventory: {}", p.display()))); }
                } else { self.directories.insert(p.to_path_buf(), stamp); }
            }
        }
        Ok(())
    }
    fn finish(&self) -> Result<(), ScopeError> {
        for (path, expected) in &self.directories {
            let md = fs::symlink_metadata(path).map_err(|e| ScopeError::Io(e.to_string()))?;
            plain_node(&md)?;
            if !md.is_dir() || !self.same_directory(path, expected, &DirectoryStamp::from(&md)) {
                return Err(ScopeError::Changed(format!("Directory changed during inventory: {}", path.display())));
            }
        }
        Ok(())
    }
}
fn read_config(path: &Path, paths: &mut PlainPaths) -> Result<(String, ConfigObservation), ScopeError> {
    paths.check(path)?;
    let before = fs::metadata(path).map_err(|e| ScopeError::Io(e.to_string()))?;
    if !before.is_file() || before.len() > MAX_CONFIG as u64 {
        return Err(ScopeError::Invalid("Config extent exceeds bound".into()));
    }
    let bytes = fs::read(path).map_err(|e| ScopeError::Io(e.to_string()))?;
    let after = fs::metadata(path).map_err(|e| ScopeError::Io(e.to_string()))?;
    if before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || bytes.len() as u64 != after.len()
    {
        return Err(ScopeError::Changed(path.display().to_string()));
    }
    let text = String::from_utf8(bytes.clone())
        .map_err(|_| ScopeError::Invalid("Resource config is not UTF-8".into()))?;
    Ok((
        text.trim_start_matches('\u{feff}').to_string(),
        ConfigObservation {
            path: fs::canonicalize(path).map_err(|e| ScopeError::Io(e.to_string()))?,
            sha256: digest(&bytes),
            bytes: bytes.len(),
        },
    ))
}
#[cfg(test)]
mod discovery_tests {
    use super::*;
    fn fixture() -> PathBuf {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target-fixtures").join(format!("scope-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        for directory in ["Data/Client", "Data/Simulation", "EP01"] {fs::create_dir_all(root.join(directory)).unwrap();}
        fs::write(root.join("Data/Client/Resource.cfg"), "Priority 10\nPackedFile *.package\n").unwrap();
        fs::write(root.join("Data/Simulation/Resource.cfg"), "Priority 10\nPackedFile *.package\n").unwrap();
        fs::write(root.join("Data/Client/Base.package"), b"").unwrap();
        fs::write(root.join("EP01/ResourceClient.cfg"), "Priority 20\nPackedFile *.package\n").unwrap();
        fs::write(root.join("EP01/ResourceSimulation.cfg"), "Priority 30\nPackedFile *.package\n").unwrap();
        fs::write(root.join("EP01/Pack.package"), b"").unwrap();
        root
    }
    fn directory_file(path: &Path) -> fs::File {
        let mut options = fs::OpenOptions::new(); options.read(true).write(true);
        #[cfg(windows)] {use std::os::windows::fs::OpenOptionsExt; options.custom_flags(0x02000000);}
        #[cfg(not(windows))] {options.write(false);}
        options.open(path).unwrap()
    }
    #[test]
    fn shared_inventory_keeps_both_config_rules_and_fresh_same_timestamp_discovery() {
        let root = fixture();let scope = GameInstallScope::discover(&root).unwrap();
        assert_eq!(scope.packages.len(),2);
        let pack = scope.packages.iter().find(|p|p.path.file_name().unwrap()=="Pack.package").unwrap();
        assert_eq!(pack.priority,30);assert_eq!(pack.rules.len(),2);
        let config = root.join("Data/Client/Resource.cfg");let stamp = fs::metadata(&config).unwrap().modified().unwrap();
        fs::write(&config,"Priority 11\nPackedFile *.package\n").unwrap();
        fs::File::options().write(true).open(&config).unwrap().set_times(fs::FileTimes::new().set_modified(stamp)).unwrap();
        assert!(scope.revalidate().is_err());
        let scope = GameInstallScope::discover(&root).unwrap();
        let directory = root.join("Data/Client");let stamp = fs::metadata(&directory).unwrap().modified().unwrap();
        fs::write(directory.join("Added.package"),b"").unwrap();
        directory_file(&directory).set_times(fs::FileTimes::new().set_modified(stamp)).unwrap();
        assert!(scope.revalidate().is_err());
        assert_eq!(GameInstallScope::discover(&root).unwrap().packages.len(),3);
        let scope = GameInstallScope::discover(&root).unwrap();let stamp = fs::metadata(&root).unwrap().modified().unwrap();
        fs::create_dir_all(root.join("EP02")).unwrap();
        fs::write(root.join("EP02/ResourceClient.cfg"),"Priority 40\nPackedFile *.package\n").unwrap();
        fs::write(root.join("EP02/New.package"),b"").unwrap();
        directory_file(&root).set_times(fs::FileTimes::new().set_modified(stamp)).unwrap();
        assert!(scope.revalidate().is_err());
        assert_eq!(GameInstallScope::discover(&root).unwrap().packages.len(),4);
    }
    #[test]
    fn final_ancestor_check_rejects_changes_after_ancestor_reuse() {
        let root = fixture();let directory = root.join("Data/Client");let mut paths = PlainPaths{scope_root:Some(root.clone()),..PlainPaths::default()};
        paths.check(&directory.join("Base.package")).unwrap();
        paths.check(&directory.join("Resource.cfg")).unwrap();
        let stamp = fs::metadata(&directory).unwrap().modified().unwrap();
        directory_file(&directory).set_times(fs::FileTimes::new().set_modified(stamp+std::time::Duration::from_secs(2))).unwrap();
        assert!(matches!(paths.finish(),Err(ScopeError::Changed(_))));
    }
    #[test]
    fn unrelated_sibling_inventory_changes_do_not_invalidate_selected_scope() {
        let root=fixture();let selected=root.join("Selected");fs::create_dir(&selected).unwrap();
        fs::write(selected.join("source.package"),b"").unwrap();
        let mut paths=PlainPaths{scope_root:Some(selected.clone()),..PlainPaths::default()};
        paths.check(&selected.join("source.package")).unwrap();
        let stamp=fs::metadata(&root).unwrap().modified().unwrap();
        fs::write(root.join("unrelated-file"),b"").unwrap();
        directory_file(&root).set_times(fs::FileTimes::new().set_modified(stamp+std::time::Duration::from_secs(2))).unwrap();
        paths.finish().unwrap();
    }
    #[test]
    fn absent_pure_conditional_is_inert_but_later_candidate_invalidates_snapshot() {
        let root=fixture();let directory=root.join("Data/Client");
        fs::write(directory.join("Resource.cfg"),"Priority 10\nPackedFile Base.package\nSelect CONSOLETRAY\nPackedFile ConsoleTray.package\nEnd\n").unwrap();
        let scope=GameInstallScope::discover(&root).unwrap();
        assert_eq!(scope.issues.len(),1);assert!(scope.issues[0].qualified_inert);
        assert!(scope.issues[0].matched_paths.is_empty());
        assert!(scope.issues[0].detail.contains("CONSOLETRAY"));
        let catalog=Catalog::default();
        assert_eq!(scope.prepare(&catalog).unwrap().coverage.unqualified_config_directives,0);
        let known=scope.packages.iter().map(|p|(p.path.clone(),p.priority,p.rules.len())).collect::<Vec<_>>();
        let stamp=fs::metadata(&directory).unwrap().modified().unwrap();
        fs::write(directory.join("ConsoleTray.package"),b"").unwrap();
        directory_file(&directory).set_times(fs::FileTimes::new().set_modified(stamp)).unwrap();
        assert!(matches!(scope.revalidate(),Err(ScopeError::Changed(_))));
        let current=GameInstallScope::discover(&root).unwrap();
        assert_eq!(current.packages.iter().map(|p|(p.path.clone(),p.priority,p.rules.len())).collect::<Vec<_>>(),known);
        assert!(!current.issues[0].qualified_inert);assert_eq!(current.issues[0].matched_paths.len(),1);
        assert_eq!(current.issues[0].matched_paths[0].file_name().unwrap(),"ConsoleTray.package");
        assert_eq!(current.prepare(&catalog).unwrap().coverage.unqualified_config_directives,1);
    }
    #[test]
    fn stateful_nested_unknown_and_nonlocal_conditions_remain_unqualified() {
        let observation=ConfigObservation{path:PathBuf::from("fixture.cfg"),sha256:"fixture".into(),bytes:0};
        for block in [
            "Select RUNTIME\nPriority 900\nPackedFile Missing.package\nEnd\n",
            "Select RUNTIME\nUnknownCommand yes\nEnd\n",
            "Select RUNTIME\nSelect NESTED\nPackedFile Missing.package\nEnd\nEnd\n",
            "Select RUNTIME\nPackedFile ../Missing.package\nEnd\n",
            "Select RUNTIME\nPackedFile %OTHER%.package\nEnd\n",
            "Select RUNTIME\nPackedFile Missing.package\n",
        ] {
            let mut issues=Vec::new();let compiled=parse_rules(block,&observation,&mut issues);
            assert!(!compiled.conditions.is_empty());
            assert!(compiled.conditions.iter().all(|c|!c.pure_file_block),"{block}");
            assert!(issues.iter().all(|i|!i.qualified_inert));
        }
        let root=fixture();let directory=root.join("Data/Client");
        fs::write(directory.join("Resource.cfg"),"Priority 10\nPackedFile Base.package\nSelect CONSOLETRAY\nPackedFile ConsoleTray.package\nEnd\n").unwrap();
        fs::create_dir(directory.join("ConsoleTray.package")).unwrap();
        let scope=GameInstallScope::discover(&root).unwrap();
        assert!(!scope.issues[0].qualified_inert);assert_eq!(scope.issues[0].matched_paths.len(),1);
    }
    #[test]
    fn fresh_leaf_and_ancestor_checks_reject_reparse_paths() {
        let root = fixture();let target = root.join("Data/Client");let link = root.join("Linked");
        #[cfg(windows)] {
            // Keep the command constant. In particular, cmd interprets the slash in
            // a PathBuf built from "Data/Client" as a switch on Windows.
            let output=std::process::Command::new("cmd").current_dir(&root)
                .args(["/d","/c","mklink","/J","Linked",r"Data\Client"]).output().unwrap();
            assert!(output.status.success(),"junction creation failed: {}",String::from_utf8_lossy(&output.stderr));
        }
        #[cfg(unix)] std::os::unix::fs::symlink(&target,&link).unwrap();
        let mut paths=PlainPaths{scope_root:Some(root.clone()),..PlainPaths::default()};paths.check(&target.join("Base.package")).unwrap();
        assert!(matches!(paths.check(&link),Err(ScopeError::Invalid(_))));
        assert!(matches!(paths.check(&link.join("Base.package")),Err(ScopeError::Invalid(_))));
        paths.directories.insert(link,DirectoryStamp::from(&fs::metadata(&target).unwrap()));
        assert!(matches!(paths.finish(),Err(ScopeError::Invalid(_))));
    }
}
fn is_pack_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 4
        && name.is_ascii()
        && ["EP", "GP", "SP", "FP"]
            .iter()
            .any(|p| name[..2].eq_ignore_ascii_case(p))
        && b[2..].iter().all(u8::is_ascii_digit)
}
fn glob(pattern: &str, name: &str) -> bool {
    if !pattern.is_ascii() || !name.is_ascii() {
        return false;
    }
    let p = pattern.to_ascii_lowercase().into_bytes();
    let n = name.to_ascii_lowercase().into_bytes();
    let (mut i, mut j, mut star, mut retry) = (0usize, 0usize, None, 0usize);
    while j < n.len() {
        if i < p.len() && (p[i] == b'?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == b'*' {
            star = Some(i);
            i += 1;
            retry = j;
        } else if let Some(s) = star {
            retry += 1;
            j = retry;
            i = s + 1;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == b'*' {
        i += 1;
    }
    i == p.len()
}
struct CompiledRules {
    rules: Vec<PriorityRule>,
    blocked_patterns: Vec<String>,
    conditions: Vec<ConditionalInventory>,
}
struct ConditionalInventory { issue_index: usize, pure_file_block: bool, patterns: Vec<String> }
fn local_pattern(pattern: &str) -> bool {
    pattern.is_ascii() && !pattern.contains("..") && !pattern.chars().any(|c|matches!(c,'\\'|'/'|':'))
}
fn inert_inventory_pattern(pattern: &str) -> bool {
    local_pattern(pattern) && pattern.bytes().all(|c|c.is_ascii_alphanumeric()||b"._-*?".contains(&c))
}
fn parse_rules(
    text: &str,
    observation: &ConfigObservation,
    issues: &mut Vec<ScopeIssue>,
) -> CompiledRules {
    let mut rules = Vec::new();
    let mut priority = None;
    let mut conditional = 0usize;
    let mut valid = true;
    let mut blocked_patterns = Vec::new();
    let mut conditions: Vec<ConditionalInventory> = Vec::new();
    let mut active_conditions: Vec<usize> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let command = parts.next().unwrap();
        let args = parts.collect::<Vec<_>>();
        if command.eq_ignore_ascii_case("Select") {
            for &active in &active_conditions { conditions[active].pure_file_block = false; }
            let condition_index=conditions.len();
            conditions.push(ConditionalInventory{issue_index:issues.len(),pure_file_block:conditional==0&&args.len()==1,patterns:Vec::new()});
            active_conditions.push(condition_index);
            conditional += 1;
            issues.push(ScopeIssue {
                path: observation.path.clone(),
                line: Some(index + 1),
                detail: format!(
                    "Conditional config retained but not evaluated: {}",
                    args.join(" ")
                ),
                qualified_inert: false, matched_paths: Vec::new(),
            });
            continue;
        }
        if command.eq_ignore_ascii_case("End") {
            if !args.is_empty() { for &active in &active_conditions { conditions[active].pure_file_block=false; } }
            if conditional == 0 {
                valid = false;
                issues.push(ScopeIssue {
                    path: observation.path.clone(),
                    line: Some(index + 1),
                    detail: "Unmatched End directive".into(),
                    qualified_inert: false, matched_paths: Vec::new(),
                });
            } else {
                conditional -= 1;
                active_conditions.pop();
            }
            continue;
        }
        if conditional > 0 {
            if command.eq_ignore_ascii_case("PackedFile") && args.len() == 1 {
                blocked_patterns.push(args[0].to_string());
                for &active in &active_conditions {
                    conditions[active].patterns.push(args[0].to_string());
                    if !inert_inventory_pattern(args[0]) { conditions[active].pure_file_block=false; }
                }
            } else {
                // Priority changes and every unknown/stateful directive keep
                // the whole condition unqualified even without current files.
                for &active in &active_conditions { conditions[active].pure_file_block=false; }
            }
            continue;
        }
        if command.eq_ignore_ascii_case("Priority") && args.len() == 1 {
            match args[0].parse::<i32>() {
                Ok(p) => priority = Some(p),
                Err(_) => {
                    valid = false;
                    priority = None;
                    issues.push(ScopeIssue {
                        path: observation.path.clone(),
                        line: Some(index + 1),
                        detail: "Invalid numeric Priority".into(),
                        qualified_inert: false, matched_paths: Vec::new(),
                    });
                }
            }
            continue;
        }
        if command.eq_ignore_ascii_case("PackedFile") && args.len() == 1 {
            let pattern = args[0];
            if !local_pattern(pattern) {
                valid = false;
                issues.push(ScopeIssue { path:observation.path.clone(),line:Some(index+1),detail:"Only local ASCII filename PackedFile rules are qualified in installed-game scope".into(),qualified_inert:false,matched_paths:Vec::new() });
                continue;
            }
            if let Some(priority) = priority {
                rules.push(PriorityRule {
                    config_path: observation.path.clone(),
                    config_sha256: observation.sha256.clone(),
                    line: index + 1,
                    pattern: pattern.into(),
                    priority,
                });
            } else {
                valid = false;
                issues.push(ScopeIssue {
                    path: observation.path.clone(),
                    line: Some(index + 1),
                    detail: "PackedFile has no explicit numeric Priority".into(),
                    qualified_inert: false, matched_paths: Vec::new(),
                });
            }
            continue;
        }
        valid = false;
        issues.push(ScopeIssue {
            path: observation.path.clone(),
            line: Some(index + 1),
            detail: format!("Unqualified directive: {command}"),
            qualified_inert: false, matched_paths: Vec::new(),
        });
    }
    if conditional != 0 {
        for &active in &active_conditions { conditions[active].pure_file_block=false; }
        valid = false;
        issues.push(ScopeIssue {
            path: observation.path.clone(),
            line: None,
            detail: "Unterminated conditional config block".into(),
            qualified_inert: false, matched_paths: Vec::new(),
        });
    }
    CompiledRules {
        rules: if valid { rules } else { Vec::new() },
        blocked_patterns,
        conditions,
    }
}
impl GameInstallScope {
    /// Observe config and list packages; no package payload or game is opened.
    pub fn discover(root: &Path) -> Result<Self, ScopeError> {
        if !root.is_absolute() {
            return Err(ScopeError::Invalid(
                "Game install root must be absolute".into(),
            ));
        }
        let mut paths = PlainPaths::default();
        paths.check(root)?;
        let root = fs::canonicalize(root).map_err(|e| ScopeError::Io(e.to_string()))?;
        paths.scope_root = Some(root.clone());
        let mut result = Self {
            root: root.clone(),
            observed_game_version: None,
            version_observation: None,
            configs: Vec::new(),
            packages: Vec::new(),
            issues: Vec::new(),
        };
        let version = root.join("Game").join("Bin").join("Default.ini");
        if version.is_file() {
            let (text, observation) = read_config(&version, &mut paths)?;
            let mut in_version = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_version = line.eq_ignore_ascii_case("[Version]");
                    continue;
                }
                if in_version {
                    if let Some((k, v)) = line.split_once('=') {
                        if k.trim().eq_ignore_ascii_case("gameversion") {
                            result.observed_game_version = Some(v.trim().to_string());
                        }
                    }
                }
            }
            result.version_observation = Some(observation);
        }
        let mut configs = Vec::new();
        for dir in [
            root.join("Data").join("Client"),
            root.join("Data").join("Simulation"),
        ] {
            let p = dir.join("Resource.cfg");
            if p.is_file() {
                configs.push(p);
            } else {
                return Err(ScopeError::Invalid(format!(
                    "Missing base resource config {}",
                    p.display()
                )));
            }
        }
        for base in [root.clone(), root.join("Delta")] {
            if !base.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&base).map_err(|e| ScopeError::Io(e.to_string()))? {
                let entry = entry.map_err(|e| ScopeError::Io(e.to_string()))?;
                let name = entry.file_name().to_string_lossy().to_string();
                if !is_pack_name(&name)
                    || !entry
                        .file_type()
                        .map_err(|e| ScopeError::Io(e.to_string()))?
                        .is_dir()
                {
                    continue;
                }
                for file in ["ResourceClient.cfg", "ResourceSimulation.cfg"] {
                    let p = entry.path().join(file);
                    if p.is_file() {
                        configs.push(p);
                    }
                }
            }
        }
        configs.sort();
        let mut packages: BTreeMap<PathBuf, PackagePriority> = BTreeMap::new();
        let mut inventories: BTreeMap<PathBuf, Vec<(PathBuf, String, bool)>> = BTreeMap::new();
        for config in configs {
            let (text, observation) = read_config(&config, &mut paths)?;
            let compiled = parse_rules(&text, &observation, &mut result.issues);
            let rules = compiled.rules;
            let directory = config.parent().unwrap();
            paths.check(directory)?;
            if !inventories.contains_key(directory) {
                let mut files = Vec::new();
                for entry in fs::read_dir(directory).map_err(|e| ScopeError::Io(e.to_string()))? {
                    let entry = entry.map_err(|e| ScopeError::Io(e.to_string()))?;
                    let is_file=entry.file_type().map_err(|e| ScopeError::Io(e.to_string()))?.is_file();
                    files.push((entry.path(), entry.file_name().to_string_lossy().to_string(), is_file));
                }
                inventories.insert(directory.to_path_buf(), files);
            }
            for condition in &compiled.conditions {
                let issue=&mut result.issues[condition.issue_index];
                issue.matched_paths=inventories[directory].iter().filter(|(_,name,_)|condition.patterns.iter().any(|p|glob(p,name))).map(|(path,_,_)|path.clone()).collect();
                issue.matched_paths.sort();
                issue.qualified_inert=condition.pure_file_block&&issue.matched_paths.is_empty();
            }
            for (entry_path, name, is_file) in &inventories[directory] {
                if !*is_file { continue; }
                if compiled.blocked_patterns.iter().any(|p| glob(p, &name)) {
                    continue;
                }
                let matching = rules
                    .iter()
                    .filter(|r| glob(&r.pattern, &name))
                    .cloned()
                    .collect::<Vec<_>>();
                if matching.is_empty() {
                    continue;
                }
                paths.check(entry_path)?;
                let path =
                    fs::canonicalize(entry_path).map_err(|e| ScopeError::Io(e.to_string()))?;
                if !path.starts_with(&root) {
                    return Err(ScopeError::Invalid(
                        "Configured package escapes install scope".into(),
                    ));
                }
                let priority = matching.iter().map(|r| r.priority).max().unwrap();
                packages
                    .entry(path.clone())
                    .and_modify(|p| {
                        p.priority = p.priority.max(priority);
                        p.rules.extend(matching.clone());
                    })
                    .or_insert(PackagePriority {
                        path,
                        priority,
                        rules: matching,
                    });
            }
            result.configs.push(observation);
        }
        result.packages = packages.into_values().collect();
        paths.finish()?;
        Ok(result)
    }
    pub fn package_paths(&self) -> Vec<PathBuf> {
        self.packages.iter().map(|p| p.path.clone()).collect()
    }
    pub fn revalidate(&self) -> Result<(), ScopeError> {
        let current = Self::discover(&self.root)?;
        let same_configs = self.configs.len() == current.configs.len()
            && self
                .configs
                .iter()
                .zip(&current.configs)
                .all(|(a, b)| a.path == b.path && a.sha256 == b.sha256);
        let same_packages = self.packages.len() == current.packages.len()
            && self
                .packages
                .iter()
                .zip(&current.packages)
                .all(|(a, b)| a.path == b.path && a.priority == b.priority);
        let same_version = self.version_observation.as_ref().map(|v| &v.sha256)
            == current.version_observation.as_ref().map(|v| &v.sha256);
        if !same_configs || !same_packages || !same_version || self.issues != current.issues {
            return Err(ScopeError::Changed(
                "Install configuration, game version or configured package inventory changed"
                    .into(),
            ));
        }
        Ok(())
    }
    pub fn prepare<'a>(&'a self, catalog: &'a Catalog) -> Result<ScopePolicy<'a>, ScopeError> {
        self.revalidate()?;
        let by_path = self
            .packages
            .iter()
            .map(|p| (&p.path, p))
            .collect::<BTreeMap<_, _>>();
        let mut priorities = Vec::new();
        let mut indexed = BTreeMap::new();
        let mut unscoped = Vec::new();
        for package in &catalog.packages {
            let path =
                fs::canonicalize(&package.path).map_err(|e| ScopeError::Io(e.to_string()))?;
            let priority = by_path.get(&path).copied();
            if priority.is_some() {
                indexed.insert(path, ());
            } else {
                unscoped.push(path);
            }
            priorities.push(priority);
        }
        let unindexed = self
            .packages
            .iter()
            .filter(|p| !indexed.contains_key(&p.path))
            .map(|p| p.path.clone())
            .collect::<Vec<_>>();
        Ok(ScopePolicy {
            scope: self,
            catalog,
            priorities,
            coverage: ScopeCoverage {
                configured_packages: self.packages.len(),
                indexed_known_packages: indexed.len(),
                unindexed_paths: unindexed,
                unscoped_catalog_paths: unscoped,
                active_pack_entitlements_verified: false,
                unqualified_config_directives: self.issues.iter().filter(|issue|!issue.qualified_inert).count(),
            },
        })
    }
}
/// Owned policy for one externally fenced immutable source epoch. This does
/// not itself claim that files/configs stayed unchanged after qualification.
#[derive(Clone,Debug)]
pub struct FrozenScopePolicy {
    priorities:Vec<Option<PackagePriority>>,
    pub coverage:ScopeCoverage,
}
impl FrozenScopePolicy {
    pub fn resolve_key(&self,catalog:&Catalog,key:ResourceKey)->EffectiveResolution {
        resolve_policy_key(catalog,key,|index|self.priorities.get(index).and_then(Option::as_ref),self.coverage.configured_scope_complete())
    }
}
fn resolve_policy_key<'a>(catalog:&Catalog,key:ResourceKey,priority:impl Fn(usize)->Option<&'a PackagePriority>,complete:bool)->EffectiveResolution {
        let candidates = catalog
            .providers(key)
            .iter()
            .map(|&provider| {
                let entry = catalog.provider(provider);
                let p = priority(provider.package_index);
                RankedProvider {
                    provider,
                    priority: p.map(|p| p.priority),
                    package_path: entry.map(|(p, _)| p.path.clone()),
                    evidence: p.map(|p| p.rules.clone()).unwrap_or_default(),
                    deleted: entry.map(|(_, e)| e.deleted()).unwrap_or(false),
                }
            })
            .collect::<Vec<_>>();
        let invalid=candidates.iter().any(|c|catalog.provider(c.provider).map(|(_,e)|e.key!=key).unwrap_or(true));
        resolve_ranked_candidates(key,candidates,invalid,complete)
}
fn resolve_ranked_candidates(key:ResourceKey,candidates:Vec<RankedProvider>,invalid:bool,complete:bool)->EffectiveResolution {
        let (state, selected) = if candidates.is_empty() {
            (EffectiveState::Missing, None)
        } else if invalid {
            (EffectiveState::InvalidProvider, None)
        } else if candidates.iter().any(|c| c.priority.is_none()) {
            (EffectiveState::UnconfiguredProvider, None)
        } else {
            let highest = candidates
                .iter()
                .map(|c| c.priority.unwrap())
                .max()
                .unwrap();
            let winners = candidates
                .iter()
                .filter(|c| c.priority == Some(highest))
                .collect::<Vec<_>>();
            match winners.as_slice() {
                winners if winners.iter().all(|w|w.deleted) => (EffectiveState::DeletedHighestPriority, None),
                [w] => {
                    if candidates.len() == 1 {
                        (EffectiveState::UniqueProvider, Some(w.provider))
                    } else {
                        (EffectiveState::UniqueHighestPriority, Some(w.provider))
                    }
                }
                _ => (EffectiveState::TiedHighestPriority, None),
            }
        };
        EffectiveResolution {
            key,
            state,
            selected,
            candidates,
            configured_scope_complete: complete,
        }
 }
impl ScopePolicy<'_> {
    /// Resolve only metadata authenticated by the exact owning catalog's
    /// complete raw-index namespace projection. This does not establish fresh
    /// source files/configs; the caller retains its final complete scope guard.
    pub fn resolve_namespace(&self,key:ResourceKey,namespace:&external_cas_assets::scan::AuthenticatedLocatorNamespace<'_>)->Result<EffectiveResolution,ScopeError>{
        if !namespace.catalog_matches(self.catalog)||key.type_id!=namespace.type_id()||namespace.group().is_some_and(|group|key.group_id!=group){return Err(ScopeError::Invalid("Locator namespace belongs to another catalog or key namespace".into()))}
        let candidates=namespace.for_key(key).map(|row|{
            let priority=self.priorities.get(row.provider.package_index).copied().flatten();
            RankedProvider{provider:row.provider,priority:priority.map(|p|p.priority),package_path:self.catalog.packages.get(row.provider.package_index).map(|package|package.path.clone()),evidence:priority.map(|p|p.rules.clone()).unwrap_or_default(),deleted:row.entry.deleted()}
        }).collect::<Vec<_>>();
        let invalid=candidates.iter().any(|candidate|namespace.entry(candidate.provider).is_none_or(|entry|entry.key!=key)||candidate.package_path.is_none());
        Ok(resolve_ranked_candidates(key,candidates,invalid,self.coverage.configured_scope_complete()))
    }
    /// Prevent a borrowed policy from being applied to a different index map.
    pub fn catalog_matches(&self,catalog:&Catalog)->bool {std::ptr::eq(self.catalog,catalog)}
    /// Reobserve the original configured inventory and this exact catalogue
    /// generation. Snapshot identity alone never establishes fresh sources.
    pub fn revalidate_scope(&self,cancel:&std::sync::atomic::AtomicBool)->Result<(),ScopeError> {
        use std::sync::atomic::Ordering;
        if cancel.load(Ordering::Relaxed){return Err(ScopeError::Invalid("Scope validation cancelled".into()));}
        self.scope.revalidate()?;
        self.catalog.validate_cached_sources(cancel).map_err(|error|ScopeError::Changed(error.to_string()))?;
        if cancel.load(Ordering::Relaxed){return Err(ScopeError::Invalid("Scope validation cancelled".into()));}Ok(())
    }
    pub fn resolve_key(&self, key: ResourceKey) -> EffectiveResolution {
        resolve_policy_key(self.catalog,key,|index|self.priorities.get(index).copied().flatten(),self.coverage.configured_scope_complete())
    }
    pub fn freeze(&self)->FrozenScopePolicy {
        FrozenScopePolicy { priorities:self.priorities.iter().map(|p|p.cloned()).collect(), coverage:self.coverage.clone() }
    }
    pub fn provider_choices(&self) -> PolicyChoices {
        self.provider_choices_for_keys(
            self.catalog
                .by_key
                .iter()
                .filter(|(_, p)| p.len() > 1)
                .map(|(k, _)| *k),
        )
    }
    /// Prefer targeted keys for a selected Sim instead of materializing decisions
    /// for every duplicate in a multi-million-resource catalog.
    pub fn provider_choices_for_keys(
        &self,
        keys: impl IntoIterator<Item = ResourceKey>,
    ) -> PolicyChoices {
        let mut choices = BTreeMap::new();
        let mut decisions = Vec::new();
        let mut keys = keys.into_iter().collect::<Vec<_>>();
        keys.sort();
        keys.dedup();
        for key in keys {
            if self.catalog.providers(key).len() < 2 {
                continue;
            }
            let resolution = self.resolve_key(key);
            if resolution.state == EffectiveState::UniqueHighestPriority {
                choices.insert(key, resolution.selected.unwrap());
            }
            decisions.push(resolution);
        }
        PolicyChoices {
            choices,
            decisions,
            coverage: self.coverage.clone(),
            observed_game_version: self.scope.observed_game_version.clone(),
        }
    }
}
