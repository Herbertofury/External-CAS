// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional, composable allocation accounting for private source reconstruction.
//! Ordinary inspection does not activate this account or alter its limits.
use crate::{CharacterError, Result};
use std::{cell::RefCell, rc::Rc};
#[derive(Default)]
pub(crate) struct State {
    pub used: usize,
    pub peak:usize,
    pub limit: usize,
}
pub(crate) type Account = Rc<RefCell<State>>;
pub(crate) fn account(limit: usize) -> Account {
    Rc::new(RefCell::new(State { used: 0, peak:0,limit }))
}
pub(crate) fn charge(account: Option<&Account>, bytes: usize) -> Result<()> {
    let Some(account) = account else {
        return Ok(());
    };
    let mut state = account.borrow_mut();
    let next = state
        .used
        .checked_add(bytes)
        .ok_or_else(|| CharacterError::Invalid("Tuning inspection heap budget overflow".into()))?;
    if next > state.limit {
        return Err(CharacterError::Invalid(
            "Tuning inspection heap budget exceeded".into(),
        ));
    }
    state.used = next;
    state.peak=state.peak.max(next);
    Ok(())
}
pub(crate) fn mark(account:Option<&Account>)->usize{account.map_or(0,|a|a.borrow().used)}
/// Release parser-local scratch after its values were dropped, retaining every
/// new source/output allocation. A negative delta releases a popped stack item.
pub(crate) fn finish(account:Option<&Account>,mark:usize,before_owned:usize,after_owned:usize)->Result<()>{
    let Some(account)=account else{return Ok(())};let mut state=account.borrow_mut();let next=if after_owned>=before_owned{mark.checked_add(after_owned-before_owned)}else{mark.checked_sub(before_owned-after_owned)}.ok_or_else(||CharacterError::Invalid("Tuning inspection heap budget accounting overflow".into()))?;
    if next>state.limit{return Err(CharacterError::Invalid("Tuning inspection heap budget exceeded".into()))}state.used=next;state.peak=state.peak.max(next);Ok(())
}
pub(crate) fn vec_owned<T>(value:&Vec<T>)->usize{value.capacity().saturating_mul(std::mem::size_of::<T>()).saturating_add(if value.capacity()>0{128}else{0})}
pub(crate) fn text_owned(value:&String)->usize{value.capacity().saturating_add(if value.capacity()>0{128}else{0})}
pub(crate) fn attrs_owned(values:&std::collections::BTreeMap<String,String>)->usize{values.iter().map(|(k,v)|k.capacity().saturating_add(v.capacity()).saturating_add(256)).sum()}
pub(crate) fn string(account: Option<&Account>, bytes: usize) -> Result<()> {
    charge(account, bytes.saturating_add(128))
}
pub(crate) fn attrs(
    account: Option<&Account>,
    values: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    if account.is_none() {
        return Ok(());
    }
    for (k, v) in values {
        charge(
            account,
            k.capacity()
                .saturating_add(v.capacity())
                .saturating_add(256),
        )?
    }
    Ok(())
}
pub(crate) fn reserve<T>(
    account: Option<&Account>,
    values: &mut Vec<T>,
    additional: usize,
) -> Result<()> {
    if account.is_none() {
        return Ok(());
    }
    let needed = values
        .len()
        .checked_add(additional)
        .ok_or_else(|| CharacterError::Invalid("Tuning inspection vector overflow".into()))?;
    if needed > values.capacity() {
        let next = values.capacity().max(8).saturating_mul(2).max(needed);
        charge(
            account,
            next.checked_mul(std::mem::size_of::<T>())
                .and_then(|n| n.checked_add(128))
                .ok_or_else(|| {
                    CharacterError::Invalid("Tuning inspection vector overflow".into())
                })?,
        )?;
        values
            .try_reserve_exact(next - values.len())
            .map_err(|_| CharacterError::Invalid("Tuning inspection allocation failed".into()))?;
    }
    Ok(())
}
pub(crate) fn push_text(account: Option<&Account>, value: &mut String, text: &str) -> Result<()> {
    if account.is_some() {
        let needed = value
            .len()
            .checked_add(text.len())
            .ok_or_else(|| CharacterError::Invalid("Tuning inspection string overflow".into()))?;
        if needed > value.capacity() {
            let next = value.capacity().max(16).saturating_mul(2).max(needed);
            string(account, next)?;
            value.try_reserve_exact(next - value.len()).map_err(|_| {
                CharacterError::Invalid("Tuning inspection string allocation failed".into())
            })?;
        }
    }
    value.push_str(text);
    Ok(())
}
pub(crate) fn is_budget(error: &CharacterError) -> bool {
    matches!(error,CharacterError::Invalid(text)if text.starts_with("Tuning inspection heap budget")||text.starts_with("Tuning inspection allocation")||text.starts_with("Tuning inspection vector")||text.starts_with("Tuning inspection string"))
}
