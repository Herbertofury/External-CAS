// SPDX-License-Identifier: GPL-3.0-or-later
//! Original source lifecycle only. No replacement panels or fabricated data.
use crate::{HostValue, SourceUiRuntime};
use std::collections::BTreeMap;

/// Original PC host-mode packet proven against the installed native producer.
/// This does not identify an EA account or describe the shared wgpu backend.
/// The producer's dynamic distributionPlatform remains deliberately unbound.
pub fn original_pc_client_context() -> HostValue {
    HostValue::Object(BTreeMap::from([
        ("isClient".into(), HostValue::Bool(true)),
        ("isDebug".into(), HostValue::Bool(false)),
        ("usingController".into(), HostValue::Bool(false)),
        ("usingMouseKeyboard".into(), HostValue::Bool(false)),
        ("razerEnabledPC".into(), HostValue::Bool(true)),
        ("swapJPControls".into(), HostValue::Bool(false)),
        ("isFeaturePreviewBuild".into(), HostValue::Bool(false)),
        ("graphicsAPI".into(), HostValue::String("DX11".into())),
    ]))
}
/// Internal immutable host table, not an original game service name. Values
/// must be source-qualified trait DTOs (or explicitly observed missing nulls).
pub const TRAIT_DATA_RECORDS_KEY: &str = "ExternalCAS.TraitDataById";
pub const TRAIT_DATA_BRIDGE: &str = "ExternalCAS.GetTraitData";

pub fn bind_trait_data(runtime: &mut SourceUiRuntime) -> Result<(), String> {
    runtime.bind_native_function(
        "gamedata.Gameplay.shared.definitions.TraitsStaticData",
        "sGetStaticDataFunc",
        TRAIT_DATA_BRIDGE,
    )
}
pub fn bind_tag_definitions(runtime: &mut SourceUiRuntime) -> Result<(), String> {
    for (member, bridge) in [
        (
            "sGetTagForHashFunc",
            crate::tag_definitions::FOR_HASH_BRIDGE,
        ),
        (
            "sGetTagHashNameFunc",
            crate::tag_definitions::HASH_NAME_BRIDGE,
        ),
    ] {
        runtime.bind_native_function("olympus.utils.TuningTagsUtils", member, bridge)?;
    }
    Ok(())
}
pub fn bind_tag_categories(runtime: &mut SourceUiRuntime) -> Result<(), String> {
    runtime.bind_native_function(
        "olympus.utils.TuningTagsUtils",
        "sGetTagCategoryForTagFunc",
        crate::tag_categories::CATEGORY_FOR_TAG_BRIDGE,
    )
}

#[derive(Clone, Debug)]
pub struct WidgetProbeTarget {
    pub name: String,
    pub on_demand: bool,
}
#[derive(Clone, Debug)]
pub struct WidgetLoadingStatus {
    pub name: String,
    pub on_demand: bool,
    /// Original IsWidgetLoaded becomes true only after Initialize returns and
    /// LayoutManager inserts the widget in its loaded map. It does not imply
    /// unrelated asynchronous content or host services are available.
    pub initialized: bool,
    pub loading_or_queued: bool,
    /// The original getter reports WidgetBase.visible only. Its loader or
    /// another ancestor can still be hidden until genuine queue completion.
    pub visible: bool,
}
pub fn widget_probe_targets(
    bundle: &crate::PreparedUiBundle,
) -> Result<Vec<WidgetProbeTarget>, String> {
    let raw = &bundle
        .resources
        .get("widgetlist.xml")
        .ok_or("Original widgetlist resource absent")?
        .runtime_bytes;
    let manifest = external_cas_fidelity::ui_layout::parse_manifest(raw)?;
    Ok(manifest
        .widgets_for_state("cas", external_cas_fidelity::ui_layout::UiPlatform::Pc)?
        .into_iter()
        .map(|widget| WidgetProbeTarget {
            name: widget.name,
            on_demand: widget.on_demand,
        })
        .collect())
}
/// Bounded read-only original services. No original protected field is changed,
/// no Initialize is called, and no loading/visibility completion is synthesized.
pub fn probe_widget_loading(
    runtime: &mut SourceUiRuntime,
    targets: &[WidgetProbeTarget],
) -> Result<Vec<WidgetLoadingStatus>, String> {
    let bytes = targets.iter().try_fold(0usize, |total, target| {
        total
            .checked_add(target.name.len() + 128)
            .ok_or("Widget probe budget overflow")
    })?;
    if bytes > 1024 * 1024 {
        return Err("Original widget probe metadata byte budget exceeded".into());
    }
    let mut result = Vec::with_capacity(targets.len());
    for target in targets {
        let mut read = |service: &str| match runtime
            .call_service(service, HostValue::String(target.name.clone()))?
        {
            HostValue::Bool(value) => Ok(value),
            _ => Err(format!(
                "Original {service} getter result is not Boolean for {}",
                target.name
            )),
        };
        result.push(WidgetLoadingStatus {
            name: target.name.clone(),
            on_demand: target.on_demand,
            initialized: read("IsWidgetLoaded")?,
            loading_or_queued: read("IsWidgetLoading")?,
            visible: read("IsWidgetVisible")?,
        });
    }
    Ok(result)
}

/// Each installed UIManager owns these two lifecycle notifications.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ManagerProgress {
    pub announced: Option<u64>,
    pub completed: Option<u64>,
}
impl ManagerProgress {
    pub fn observe(&mut self, request:&crate::HostRequest)->Result<(),String>{
        use crate::{HostBridge,HostValue as V};
        if request.request_id==0 {return Err("A manager event requires a source request ID".into());}
        match (&request.bridge,request.name.as_str(),request.args.as_slice()) {
            (HostBridge::CallGameService,"NotifyUIManagerLoaded",
                [V::String(name),V::Null,V::Bool(true)]) if name==&request.name && self.announced.is_none()=>{
                    self.announced=Some(request.request_id);
                }
            (HostBridge::SendGameMessage,"GameStateLoadComplete",
                [V::String(name),V::Number(983_016_380.0)]) if name==&request.name &&
                    self.announced.is_some_and(|id|id<request.request_id) && self.completed.is_none()=>{
                    self.completed=Some(request.request_id);
                }
            _=>return Err("Unexpected manager event, payload, state, or order".into()),
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct BootstrapStatus {
    pub manager:ManagerProgress,
    pub display_bindings: crate::display_bindings::BindingBatchStatus,
    pub definitions_ready: bool,
    pub localization_bound: bool,
    pub source_root_ready: bool,
    pub widget_initialized: bool,
    /// Original UIContainer LayoutManager service. None means that its CAS
    /// lifecycle has not registered the service yet, not that loading finished.
    pub game_state_loading: Option<bool>,
    pub trait_data_bound: bool,
    pub tag_definitions_bound: bool,
    pub tag_categories_bound: bool,
    pub widget_loading: Vec<WidgetLoadingStatus>,
    pub widget_probe_tick: u64,
    pub widget_probe_error: Option<String>,
    pub errors: Vec<String>,
}

impl BootstrapStatus {
    pub fn container_loaded(&self)->bool {
        self.manager.announced.is_some() && self.manager.completed.is_some() &&
        self.definitions_ready && self.localization_bound && self.source_root_ready &&
        self.game_state_loading==Some(false) && self.widget_probe_error.is_none() &&
        self.errors.is_empty() && self.widget_probe_tick>0 &&
        self.widget_loading.iter().any(|s|!s.on_demand) &&
        self.widget_loading.iter().all(|s|!s.loading_or_queued && (s.on_demand || s.initialized))
    }
}

/// Read the original container's lifecycle without altering visibility or
/// dispatching a completion message. UIContainer is the manager itself; unlike
/// standalone movies it does not have a wrapper.widget child.
pub fn probe_container_loading(
    runtime: &mut SourceUiRuntime,
    root: u64,
) -> Result<Option<bool>, String> {
    match runtime.get_source_property(root, "mGameState")? {
        HostValue::Number(value) if value == 983_016_380.0 => {}
        HostValue::Number(_) | HostValue::Null | HostValue::Undefined => return Ok(None),
        _ => return Err("Original UIContainer game state type differs".into()),
    }
    match runtime.call_service("IsUILoading", HostValue::Null)? {
        HostValue::Bool(value) => Ok(Some(value)),
        _ => Err("Original LayoutManager IsUILoading result is not Boolean".into()),
    }
}

pub fn bind_localization(runtime: &mut SourceUiRuntime) -> Result<(), String> {
    runtime.bind_native_function_projected(
        "olympus.localization.LocKey",
        "sGetLocalizedStringFunc",
        "ExternalCAS.GetLocalizedString",
        &["hash", "tokens", "flags"],
    )
}

/// UIContainer initializes its own original managers. A standalone widget uses
/// its actual wrapper.widget; it must never be confused with the wrapper root.
pub fn initialize_widget(runtime: &mut SourceUiRuntime, name: &str) -> Result<u64, String> {
    try_initialize_widget(runtime, name)?
        .ok_or_else(|| "Original movie wrapper/widget is not ready".into())
}
/// Waiting for the genuine frame-script-created widget is not an initialization
/// error. Once Initialize is invoked, its error is retained and never retried.
pub fn try_initialize_widget(
    runtime: &mut SourceUiRuntime,
    name: &str,
) -> Result<Option<u64>, String> {
    let root = match runtime.retain_source_root() {
        Ok(HostValue::Avm2Handle(root)) => root,
        Ok(HostValue::Null | HostValue::Undefined) => return Ok(None),
        Err(e) if e.contains("not ready") => return Ok(None),
        _ => return Err("Original source root is not an object".into()),
    };
    let stage = match runtime.get_source_property(root, "stage")? {
        HostValue::Avm2Handle(stage) => stage,
        HostValue::Null | HostValue::Undefined => return Ok(None),
        _ => return Err("Original source stage is not an object".into()),
    };
    let widget = match runtime.get_source_property(root, "widget")? {
        HostValue::Avm2Handle(widget) => widget,
        HostValue::Null | HostValue::Undefined => return Ok(None),
        _ => return Err("Original movie wrapper has no source widget".into()),
    };
    runtime.set_source_property(stage, "scaleMode", HostValue::String("noScale".into()))?;
    runtime.set_source_property(stage, "align", HostValue::String("TL".into()))?;
    runtime.set_source_property(widget, "WidgetName", HostValue::String(name.into()))?;
    runtime.call_source_method(widget, "Initialize", vec![])?;
    Ok(Some(widget))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_manager_notifications_are_typed_ordered_and_one_shot(){
        use crate::{HostRequest,HostBridge,HostValue as V};
        let mut state=ManagerProgress::default();
        let start=HostRequest{request_id:1,bridge:HostBridge::CallGameService,name:"NotifyUIManagerLoaded".into(),
            args:vec![V::String("NotifyUIManagerLoaded".into()),V::Null,V::Bool(true)]};
        let finish=HostRequest{request_id:2,bridge:HostBridge::SendGameMessage,name:"GameStateLoadComplete".into(),
            args:vec![V::String("GameStateLoadComplete".into()),V::Number(983_016_380.)]};
        assert!(state.observe(&finish).is_err());
        let mut wrong=start.clone();wrong.args.pop();
        assert!(state.observe(&wrong).is_err());
        state.observe(&start).unwrap();
        assert!(state.observe(&start).is_err());
        wrong=finish.clone();wrong.args[1]=V::Number(7.);
        assert!(state.observe(&wrong).is_err());
        state.observe(&finish).unwrap();
        assert_eq!(state.completed,Some(2));
        assert!(state.observe(&finish).is_err());
        assert!(!BootstrapStatus{manager:state,..Default::default()}.container_loaded());
    }
    #[test]
    fn pc_context_keeps_original_types_without_a_distribution_identity_guess() {
        let HostValue::Object(packet) = original_pc_client_context() else {
            panic!()
        };
        assert_eq!(packet.len(), 8);
        assert_eq!(packet["isClient"], HostValue::Bool(true));
        assert_eq!(packet["usingMouseKeyboard"], HostValue::Bool(false));
        assert_eq!(packet["usingController"], HostValue::Bool(false));
        assert_eq!(packet["graphicsAPI"], HostValue::String("DX11".into()));
        assert!(!packet.contains_key("distributionPlatform"));
    }
}
