// SPDX-License-Identifier: GPL-3.0-or-later
//! Selective combined XML/shared-reference observation. Scales are observed
//! asset values; native context/precedence qualification is never inferred.
use crate::*;
use crate::tuning_budget as heap;
use quick_xml::{events::Event, Reader, XmlVersion};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Debug, Default)]
pub struct TuningContext {
    pub ages: Option<Vec<String>>,
    pub genders: Option<Vec<String>>,
    pub species: Option<Vec<String>>,
    pub occult: Option<Vec<String>>,
}
#[derive(Clone, Debug)]
pub struct TuningRecord {
    pub instance: u64,
    pub resource_namespace: String,
    pub context: TuningContext,
    pub modifier_names: BTreeMap<u64, String>,
    pub scales: BTreeMap<u64, f32>,
    /// Every source occurrence, including duplicate names/scales, remains visible.
    pub scale_bindings: Vec<(u64, String, f32)>,
    pub duplicate_names: Vec<(u64, String)>,
    pub resolved_xml: Option<Vec<u8>>,
    pub issues: Vec<String>,
}
#[derive(Clone, Debug)]
pub struct CombinedXmlInspection {
    pub records: Vec<TuningRecord>,
    pub retained_nodes: usize,
    pub shared_entries: usize,
    pub issues: Vec<String>,
}
#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub(crate) tag: String,
    pub(crate) attrs: BTreeMap<String, String>,
    pub(crate) text: String,
    pub(crate) children: Vec<usize>,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct ResolvedTuningNode {
    pub tag: String,
    pub attrs: BTreeMap<String, String>,
    pub text: String,
    pub children: Vec<ResolvedTuningNode>,
}
type Expanded = ResolvedTuningNode;
pub(crate) type NodeInput = (Vec<Node>, Vec<(usize, String)>, Vec<usize>, bool);
fn invalid(s: impl Into<String>) -> CharacterError {
    CharacterError::Invalid(s.into())
}
fn attrs_budget(e:&quick_xml::events::BytesStart<'_>,budget:Option<&heap::Account>)->Result<BTreeMap<String,String>>{
    let mut out = BTreeMap::new();
    for a in e.attributes() {
        let a = a.map_err(|e| invalid(e.to_string()))?;
        heap::charge(budget,a.key.as_ref().len().saturating_mul(3).saturating_add(a.value.len().saturating_mul(4)).saturating_add(512))?;
        let name = a.key.as_ref().to_string();
        let value = a
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|e| invalid(e.to_string()))?
            .into_owned();
        if out.insert(name, value).is_some() {
            return Err(invalid("Duplicate XML attribute"));
        }
    }
    Ok(out)
}
fn expand(
    id: usize,
    nodes: &[Node],
    shared: &BTreeMap<String, Vec<usize>>,
    path: &mut BTreeSet<usize>,
    visits: &mut usize,
    depth: usize,
) -> Result<Expanded> {
    expand_budget(id,nodes,shared,path,visits,depth,None,None)
}
fn expand_budget(id:usize,nodes:&[Node],shared:&BTreeMap<String,Vec<usize>>,path:&mut BTreeSet<usize>,visits:&mut usize,depth:usize,budget:Option<&heap::Account>,cancel:Option<&AtomicBool>)->Result<Expanded>{
    if depth > 64 || *visits >= 100000 {
        return Err(invalid("Tuning expansion budget"));
    }
    *visits += 1;
    if *visits%256==0 {if let Some(cancel)=cancel {check(cancel)?;}}
    heap::charge(budget,128)?;
    if !path.insert(id) {
        return Err(invalid("Tuning shared/node cycle"));
    }
    let node = nodes.get(id).ok_or_else(|| invalid("Tuning node index"))?;
    let result = if node.tag == "r" {
        let key = node
            .attrs
            .get("x")
            .ok_or_else(|| invalid("Shared reference lacks x"))?;
        let targets = shared
            .get(key)
            .ok_or_else(|| invalid("Shared reference target absent"))?;
        if targets.len() != 1 {
            return Err(invalid("Duplicate shared reference ID"));
        }
        let mut target = expand_budget(targets[0], nodes, shared, path, visits, depth + 1,budget,cancel)?;
        if let Some(name) = node.attrs.get("n") {
            heap::string(budget,name.len().saturating_add(256))?;
            target.attrs.entry("n".into()).or_insert(name.clone());
        }
        target
    } else {
        if !node.text.trim().is_empty() && !node.children.is_empty() {
            return Err(invalid("Mixed tuning text/children is unqualified"));
        }
        heap::charge(budget,std::mem::size_of::<Expanded>()+128)?;heap::string(budget,node.tag.len())?;heap::string(budget,node.text.len())?;heap::attrs(budget,&node.attrs)?;
        let mut children=if budget.is_some(){Vec::new()}else{Vec::with_capacity(node.children.len())};heap::reserve(budget,&mut children,node.children.len())?;
        for child in &node.children{children.push(expand_budget(*child,nodes,shared,path,visits,depth+1,budget,cancel)?);}
        Expanded {
            tag: node.tag.clone(),
            attrs: node.attrs.clone(),
            text: node.text.clone(),
            children,
        }
    };
    path.remove(&id);
    Ok(result)
}
fn texts(node: &Expanded, out: &mut Vec<String>) -> Result<()> {
    if !["L", "E", "T", "U", "V"].contains(&node.tag.as_str()) {
        return Err(invalid(format!(
            "Unsupported tuning value tag {}",
            node.tag
        )));
    }
    if !node.text.trim().is_empty() {
        out.push(node.text.trim().into());
    }
    for child in &node.children {
        texts(child, out)?;
    }
    if out.len() > 128 {
        return Err(invalid("Context token budget"));
    }
    Ok(())
}
fn write_xml(n: &Expanded, out: &mut String) {
    out.push('<');
    out.push_str(&n.tag);
    for (k, v) in &n.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&quick_xml::escape::escape(v));
        out.push('"');
    }
    out.push('>');
    out.push_str(&quick_xml::escape::escape(&n.text));
    for c in &n.children {
        write_xml(c, out);
    }
    out.push_str("</");
    out.push_str(&n.tag);
    out.push('>');
}
fn parse_record(node: &Expanded, namespace: String) -> Result<TuningRecord> {
    let instance = node
        .attrs
        .get("s")
        .ok_or_else(|| invalid("Tuning instance absent"))?
        .parse::<u64>()
        .map_err(|_| invalid("Tuning instance is not decimal uint64"))?;
    let mut record = TuningRecord {
        instance,
        resource_namespace: namespace,
        context: TuningContext::default(),
        modifier_names: BTreeMap::new(),
        scales: BTreeMap::new(),
        scale_bindings: vec![],
        duplicate_names: vec![],
        resolved_xml: None,
        issues: vec![],
    };
    let mut current = None;
    let mut seen_context = BTreeSet::new();
    fn visit(
        n: &Expanded,
        r: &mut TuningRecord,
        current: &mut Option<(u64, String)>,
        seen: &mut BTreeSet<String>,
    ) -> Result<()> {
        if let Some(name) = n.attrs.get("n") {
            if ["Ages", "Genders", "Species", "OccultType"].contains(&name.as_str()) {
                if !seen.insert(name.clone()) {
                    return Err(invalid("Duplicate tuning context field"));
                }
                let mut values = vec![];
                texts(n, &mut values)?;
                let known = match name.as_str() {
                    "Ages" => vec![
                        "INFANT",
                        "TODDLER",
                        "CHILD",
                        "TEEN",
                        "YOUNGADULT",
                        "ADULT",
                        "ELDER",
                    ],
                    "Genders" => vec!["MALE", "FEMALE"],
                    "Species" => vec!["HUMAN", "SMALLDOG", "DOG", "CAT", "FOX", "HORSE"],
                    _ => vec![
                        "HUMAN", "VAMPIRE", "ALIEN", "MERMAID", "WITCH", "WEREWOLF", "FAIRY",
                    ],
                };
                if values.iter().any(|v| !known.contains(&v.as_str())) {
                    r.issues.push(format!("Unknown native context token in {name}: {values:?}; retained without inferred meaning"));
                }
                match name.as_str() {
                    "Ages" => r.context.ages = Some(values),
                    "Genders" => r.context.genders = Some(values),
                    "Species" => r.context.species = Some(values),
                    _ => r.context.occult = Some(values),
                }
            } else if name == "ModifierName" {
                if !n.children.is_empty() || n.text.is_empty() || n.text != n.text.trim() {
                    return Err(invalid("Unsupported modifier name text"));
                }
                let key = external_cas_scene::fnv64(&n.text).map_err(invalid)?;
                if r.modifier_names.contains_key(&key) {
                    r.duplicate_names.push((key, n.text.clone()));
                } else {
                    r.modifier_names.insert(key, n.text.clone());
                }
                *current = Some((key, n.text.clone()));
            } else if name == "Scale" {
                if !n.children.is_empty() {
                    return Err(invalid("Scale contains child structure"));
                }
                let (key, modifier_name) = current
                    .as_ref()
                    .ok_or_else(|| invalid("Scale has no preceding modifier name"))?;
                let scale = n
                    .text
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| invalid("Scale number"))?;
                if !scale.is_finite() {
                    return Err(invalid("Nonfinite tuning scale"));
                }
                r.scale_bindings.push((*key, modifier_name.clone(), scale));
                if r.scales.contains_key(key) {
                    r.issues.push(format!("Repeated scale for {key:016X} retained; reference dictionary keeps its first occurrence"));
                } else {
                    r.scales.insert(*key, scale);
                }
            }
        }
        for c in &n.children {
            visit(c, r, current, seen)?;
        }
        Ok(())
    }
    visit(node, &mut record, &mut current, &mut seen_context)?;
    let mut xml = String::new();
    write_xml(node, &mut xml);
    record.resolved_xml = Some(xml.into_bytes());
    Ok(record)
}
/// Bounded selective parser. Only shared-group nodes and the exact modifier
/// class are retained; unrelated combined records are streamed past.
pub fn inspect_combined_xml(bytes: &[u8], cancel: &AtomicBool) -> Result<CombinedXmlInspection> {
    let (nodes, roots, groups, _) =
        read_combined_xml_nodes(bytes, &["Client_CASModifierTuning"], cancel, false)?;
    inspect_nodes(nodes, roots, groups, cancel)
}
pub(crate) fn read_combined_xml_nodes(
    bytes: &[u8],
    classes: &[&str],
    cancel: &AtomicBool,
    allow_standalone: bool,
) -> Result<NodeInput> {
    read_combined_xml_nodes_budget(bytes,classes,cancel,allow_standalone,None)
}
pub(crate) fn read_combined_xml_nodes_budget(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,allow_standalone:bool,budget:Option<&heap::Account>)->Result<NodeInput>{
    check(cancel)?;
    if bytes.len() > 32 * 1024 * 1024 {
        return Err(CharacterError::Unsupported(
            "Combined XML byte budget".into(),
        ));
    }
    let mut reader = Reader::from_reader(bytes);
    let mut stack: Vec<(String, Option<usize>, Option<String>)> = vec![];
    let mut nodes: Vec<Node> = vec![];
    let mut roots = vec![];
    let mut groups = vec![];
    let mut events = 0usize;
    let mut text_bytes = 0usize;
    let mut top = None;
    let mut owned=0usize;
    loop {
        let mark=heap::mark(budget);let before_owned=owned;
        events += 1;
        if events > 6_000_000 {
            return Err(invalid("Combined XML event budget"));
        }
        if events % 1024 == 0 {
            check(cancel)?;
        }
        let event = reader.read_event().map_err(|e| invalid(e.to_string()))?;
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::Start(e) | Event::Empty(e) => {
                heap::string(budget,e.name().as_ref().len().saturating_mul(3))?;
                let tag = e.name().as_ref().to_string();
                let attributes = attrs_budget(&e,budget)?;
                if stack.is_empty() {
                    if top.is_some() {
                        return Err(invalid("Multiple combined XML roots"));
                    }
                    heap::string(budget,tag.len())?;owned=owned.saturating_add(tag.len()+128);top = Some(tag.clone());
                }
                let parent = stack.last().and_then(|v| v.1);
                let direct_group =
                    tag == "g" && stack.last().map(|v| v.0.as_str()) == Some("combined");
                let record = tag == "I"
                    && attributes
                        .get("c")
                        .is_some_and(|c| classes.contains(&c.as_str()))
                    && (stack.last().map(|v| v.0.as_str()) == Some("R") || (allow_standalone && stack.is_empty()));
                let capture = parent.is_some() || direct_group || record;
                let id = if capture {
                    if nodes.len() >= 500_000 {
                        return Err(invalid("Selective combined node budget"));
                    }
                    let id = nodes.len();
                    let before=heap::vec_owned(&nodes);heap::reserve(budget,&mut nodes,1)?;heap::string(budget,tag.len())?;heap::attrs(budget,&attributes)?;if budget.is_some(){owned=owned.saturating_add(heap::vec_owned(&nodes).saturating_sub(before)).saturating_add(tag.len()+128).saturating_add(heap::attrs_owned(&attributes));}
                    nodes.push(Node {
                        tag: tag.clone(),
                        attrs: attributes.clone(),
                        text: String::new(),
                        children: vec![],
                    });
                    if let Some(parent) = parent {
                        let before=heap::vec_owned(&nodes[parent].children);heap::reserve(budget,&mut nodes[parent].children,1)?;owned=owned.saturating_add(heap::vec_owned(&nodes[parent].children).saturating_sub(before));nodes[parent].children.push(id);
                    }
                    if direct_group {
                        let before=heap::vec_owned(&groups);heap::reserve(budget,&mut groups,1)?;owned=owned.saturating_add(heap::vec_owned(&groups).saturating_sub(before));groups.push(id);
                    }
                    if record {
                        let before=heap::vec_owned(&roots);heap::reserve(budget,&mut roots,1)?;owned=owned.saturating_add(heap::vec_owned(&roots).saturating_sub(before));
                        if let Some(namespace)=stack.last().and_then(|v|v.2.as_ref()).or_else(||attributes.get("i")){heap::string(budget,namespace.len())?;owned=owned.saturating_add(namespace.len()+128);}
                        roots.push((
                            id,
                            stack.last().and_then(|v| v.2.clone()).or_else(||attributes.get("i").cloned()).unwrap_or_default(),
                        ));
                    }
                    Some(id)
                } else {
                    None
                };
                let namespace = if tag == "R" {
                    if let Some(value)=attributes.get("n"){heap::string(budget,value.len())?;}
                    attributes.get("n").cloned()
                } else {
                    None
                };
                if !empty {
                    if stack.len() >= 64 {
                        return Err(invalid("Combined XML depth budget"));
                    }
                    let before=heap::vec_owned(&stack);heap::reserve(budget,&mut stack,1)?;owned=owned.saturating_add(heap::vec_owned(&stack).saturating_sub(before)).saturating_add(heap::text_owned(&tag)).saturating_add(namespace.as_ref().map_or(0,heap::text_owned));stack.push((tag, id, namespace));
                }
            }
            Event::End(e) => {
                heap::string(budget,e.name().as_ref().len().saturating_mul(3))?;let tag = e.name().as_ref().to_string();
                let (last, _, namespace) = stack
                    .pop()
                    .ok_or_else(|| invalid("Unexpected XML closing element"))?;
                owned=owned.saturating_sub(heap::text_owned(&last).saturating_add(namespace.as_ref().map_or(0,heap::text_owned)));
                if tag != last {
                    return Err(invalid("Mismatched XML closing element"));
                }
            }
            Event::Text(t) => {
                if let Some(id) = stack.last().and_then(|v| v.1) {
                    heap::string(budget,t.len().saturating_mul(4))?;let text = t.xml10_content();
                    text_bytes += text.len();
                    if text_bytes > 64 * 1024 * 1024 || nodes[id].text.len() + text.len() > 65536 {
                        return Err(invalid("Tuning text budget"));
                    }
                    let before=heap::text_owned(&nodes[id].text);heap::push_text(budget,&mut nodes[id].text,&text)?;owned=owned.saturating_add(heap::text_owned(&nodes[id].text).saturating_sub(before));
                }
            }
            Event::CData(t) => {
                if let Some(id) = stack.last().and_then(|v| v.1) {
                    heap::string(budget,t.len().saturating_mul(4))?;let text = t.xml10_content();
                    text_bytes += text.len();
                    if text_bytes > 64 * 1024 * 1024 {
                        return Err(invalid("Tuning text budget"));
                    }
                    let before=heap::text_owned(&nodes[id].text);heap::push_text(budget,&mut nodes[id].text,&text)?;owned=owned.saturating_add(heap::text_owned(&nodes[id].text).saturating_sub(before));
                }
            }
            Event::GeneralRef(r) => {
                if let Some(id) = stack.last().and_then(|v| v.1) {
                    let text = format!("&{};", r.as_ref());
                    let value =
                        quick_xml::escape::unescape(&text).map_err(|e| invalid(e.to_string()))?;
                    nodes[id].text.push_str(&value);
                }
            }
            Event::DocType(_) => {
                return Err(CharacterError::Unsupported(
                    "Combined XML DTD/entity declarations".into(),
                ))
            }
            Event::Eof => break,
            _ => {}
        }
        heap::finish(budget,mark,before_owned,owned)?;
    }
    check(cancel)?;
    let standalone=allow_standalone && top.as_deref()==Some("I");
    if !stack.is_empty() || (top.as_deref() != Some("combined") && !standalone) {
        return Err(invalid("Expected complete combined XML root"));
    }
    Ok((nodes, roots, groups, standalone))
}
pub(crate) fn inspect_nodes(
    nodes: Vec<Node>,
    roots: Vec<(usize, String)>,
    groups: Vec<usize>,
    cancel: &AtomicBool,
) -> Result<CombinedXmlInspection> {
    let mut out = CombinedXmlInspection {
        records: vec![],
        retained_nodes: nodes.len(),
        shared_entries: 0,
        issues: vec![],
    };
    let mut shared: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    if groups.len() != 1 {
        out.issues
            .push("Combined XML requires exactly one shared group".into());
    } else {
        for child in &nodes[groups[0]].children {
            if let Some(x) = nodes[*child].attrs.get("x") {
                shared.entry(x.clone()).or_default().push(*child);
            } else {
                out.issues.push("Shared child without x ID".into());
            }
        }
    }
    out.shared_entries = shared.len();
    for (id, namespace) in roots {
        check(cancel)?;
        let result = expand(id, &nodes, &shared, &mut BTreeSet::new(), &mut 0, 0)
            .and_then(|n| parse_record(&n, namespace));
        match result {
            Ok(r) => out.records.push(r),
            Err(e) => out
                .issues
                .push(format!("Modifier tuning record unresolved: {e}")),
        }
    }
    Ok(out)
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct ResolvedTuningRecord {
    pub instance: u64,
    pub class: String,
    pub resource_namespace: String,
    pub root: ResolvedTuningNode,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct CombinedClassInspection {
    pub records: Vec<ResolvedTuningRecord>,
    pub retained_nodes: usize,
    pub shared_entries: usize,
    pub issues: Vec<String>,
}
/// Bounded exact-class selector over the same schema-checked DATA/XML readers.
/// Leaves all class fields/tokens uninterpreted. The source payload remains the
/// byte authority; returned trees resolve shared references for read-only use.
pub fn inspect_combined_classes(
    bytes: &[u8],
    classes: &[&str],
    cancel: &AtomicBool,
) -> Result<CombinedClassInspection> {
    inspect_classes_inner(bytes,classes,cancel,false)
}
/// Also accepts a real standalone I document (e.g. user-authorized tuning mod)
/// without synthesizing a combined wrapper. Root i is retained as namespace;
/// no TGI or class defaults are inferred.
pub fn inspect_tuning_classes(bytes:&[u8],classes:&[&str],cancel:&AtomicBool)->Result<CombinedClassInspection>{
    inspect_classes_inner(bytes,classes,cancel,true)
}
/// Composable bound includes parser scratch, cloned strings, selected trees and
/// every shared-reference expansion. The charge is conservative and can be
/// added to the caller's other retained source/geometry allocations.
pub fn inspect_combined_classes_with_budget(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,max_heap_bytes:usize)->Result<(CombinedClassInspection,usize)>{
    inspect_budgeted(bytes,classes,cancel,false,max_heap_bytes)
}
pub fn inspect_tuning_classes_with_budget(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,max_heap_bytes:usize)->Result<(CombinedClassInspection,usize)>{
    inspect_budgeted(bytes,classes,cancel,true,max_heap_bytes)
}
fn inspect_budgeted(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,standalone:bool,max_heap_bytes:usize)->Result<(CombinedClassInspection,usize)>{
    check(cancel)?;if max_heap_bytes<1024{return Err(invalid("Tuning inspection heap budget exceeded"))}let account=heap::account(max_heap_bytes);heap::charge(Some(&account),1024)?;
    let result=inspect_classes_inner_budget(bytes,classes,cancel,standalone,Some(&account))?;let used=account.borrow().peak;Ok((result,used))
}
fn inspect_classes_inner(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,allow_standalone:bool)->Result<CombinedClassInspection>{
    inspect_classes_inner_budget(bytes,classes,cancel,allow_standalone,None)
}
fn inspect_classes_inner_budget(bytes:&[u8],classes:&[&str],cancel:&AtomicBool,allow_standalone:bool,budget:Option<&heap::Account>)->Result<CombinedClassInspection>{
    if classes.is_empty()
        || classes.len() > 32
        || classes
            .iter()
            .any(|c| c.is_empty() || c.len() > 128 || !c.is_ascii())
    {
        return Err(invalid("Combined class selector bound"));
    }
    let (nodes, roots, groups, standalone) = if bytes.starts_with(b"DATA") {
        crate::packed::read_combined_data_nodes_budget(bytes, classes, cancel,budget.cloned())?
    } else {
        read_combined_xml_nodes_budget(bytes, classes, cancel,allow_standalone,budget)?
    };
    let mut out = CombinedClassInspection {
        records: vec![],
        retained_nodes: nodes.len(),
        shared_entries: 0,
        issues: vec![],
    };
    let mut shared: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    if groups.len() != 1 && !standalone {
        heap::reserve(budget,&mut out.issues,1)?;heap::string(budget,128)?;out.issues
            .push("Combined input requires exactly one shared group".into());
    } else if !standalone {
        for child in &nodes[groups[0]].children {
            if let Some(x) = nodes[*child].attrs.get("x") {
                heap::string(budget,x.len())?;heap::charge(budget,256)?;
                let values=shared.entry(x.clone()).or_default();heap::reserve(budget,values,1)?;values.push(*child);
            } else {
                heap::reserve(budget,&mut out.issues,1)?;heap::string(budget,128)?;out.issues.push("Shared child without x ID".into());
            }
        }
    }
    out.shared_entries = shared.len();
    for (id, resource_namespace) in roots {
        check(cancel)?;
        let result =
            expand_budget(id, &nodes, &shared, &mut BTreeSet::new(), &mut 0, 0,budget,if budget.is_some(){Some(cancel)}else{None}).and_then(|root| {
                let instance = root
                    .attrs
                    .get("s")
                    .ok_or_else(|| invalid("Tuning instance absent"))?
                    .parse::<u64>()
                    .map_err(|_| invalid("Tuning instance is not decimal uint64"))?;
                if let Some(class)=root.attrs.get("c"){heap::string(budget,class.len())?;}
                let class = root
                    .attrs
                    .get("c")
                    .ok_or_else(|| invalid("Tuning class absent"))?
                    .clone();
                Ok(ResolvedTuningRecord {
                    instance,
                    class,
                    resource_namespace,
                    root,
                })
            });
        match result {
            Ok(record) => {heap::reserve(budget,&mut out.records,1)?;out.records.push(record)},
            Err(e) => {if heap::is_budget(&e)||matches!(e,CharacterError::Cancelled){return Err(e)}heap::reserve(budget,&mut out.issues,1)?;heap::string(budget,131072)?;out.issues.push(format!("Class record unresolved: {e}"))},
        }
    }
    Ok(out)
}
