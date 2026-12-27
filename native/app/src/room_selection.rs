//! Resolve user-selected room overrides separately from character diagnostics.
use external_cas_room::{ModsActivation, RoomModsRequest};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoomSelection {
    pub root: Option<PathBuf>,
    pub packages: Vec<PathBuf>,
    pub offline_preview: bool,
}

impl RoomSelection {
    pub fn validate(&self) -> Result<(), String> {
        let Some(root) = &self.root else {
            return if self.packages.is_empty() && !self.offline_preview {
                Ok(())
            } else {
                Err("Choose --room-mods first. A room package does not replace the character resource scope.".into())
            };
        };
        if !root.is_absolute() || !root.file_name().is_some_and(|s| s.eq_ignore_ascii_case("Mods"))
            || root.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err("Choose the profile's absolute Mods folder.".into());
        }
        if self.packages.iter().any(|file| {
            !file.starts_with(root)
                || file.components().any(|c| matches!(c, Component::ParentDir))
                || !file.extension().is_some_and(|s| s.eq_ignore_ascii_case("package"))
        }) {
            return Err("Selected backgrounds must be .package files inside the chosen Mods folder.".into());
        }
        let unique: std::collections::HashSet<_> = self.packages.iter().map(|p| crate::provider_key(p)).collect();
        if unique.len() != self.packages.len() {
            return Err("The same room package was selected more than once.".into());
        }
        Ok(())
    }

    pub fn request(&self) -> Result<Option<RoomModsRequest>, String> {
        self.validate()?;
        let Some(root) = &self.root else { return Ok(None); };
        let mut req = RoomModsRequest::configured(root);
        if self.offline_preview {
            req.activation = ModsActivation::ExplicitOfflinePreview;
        }
        if !self.packages.is_empty() {
            req.candidate_paths = Some(self.packages.clone());
        }
        Ok(Some(req))
    }

    pub fn provider_count(&self, scene: &external_cas_room::RoomScene) -> usize {
        scene.provider_decisions.iter().filter(|d| self.provides(&d.selected.provider_path)).count()
    }

    pub fn provides(&self, provider: &Path) -> bool {
        self.root.as_ref().is_some_and(|root|
            provider.ancestors().any(|parent| crate::same_provider_path(root,parent)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_room_never_replaces_installed_character_dependencies() {
        let root = std::env::current_dir().unwrap().join("Mods");
        let file = root.join("studio").join("custom.package");
        let selection = RoomSelection {root: Some(root.clone()), packages: vec![file.clone()], offline_preview: false};
        let request = selection.request().unwrap().unwrap();
        assert_eq!(request.activation, ModsActivation::RequireObservedEnabled);
        assert_eq!(request.candidate_paths, Some(vec![file.clone()]));
        assert_eq!(request.options_path, root.parent().map(|d| d.join("Options.ini")));
        assert!(selection.provides(&file));
        assert!(!selection.provides(&root.with_file_name("Mods-copy").join("custom.package")));
        let json = serde_json::to_vec(&selection).unwrap();
        assert_eq!(serde_json::from_slice::<RoomSelection>(&json).unwrap(),selection);
        for bad in [root.join("../custom.package"), root.with_file_name("outside.package"), root.join("code.ts4script")] {
            assert!(RoomSelection {packages:vec![bad], ..selection.clone()}.request().is_err());
        }
        assert!(RoomSelection {packages:vec![file.clone(),file], ..selection.clone()}.request().is_err());
        assert!(RoomSelection {root:None,..selection.clone()}.request().is_err());
        assert_eq!(RoomSelection {offline_preview:true,..selection}.request().unwrap().unwrap().activation,
                   ModsActivation::ExplicitOfflinePreview);
    }
}
