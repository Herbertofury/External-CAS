// SPDX-License-Identifier: GPL-3.0-or-later
//! Authenticate a complete type/group namespace without hydrating full package
//! entry vectors. Every original package is scanned, including SQL zero-match
//! packages, so omissions in the locator table cannot shrink the namespace.
use super::*;
use external_cas_assets::{
    dbpf::project_authenticated_index,
    scan::{AuthenticatedLocator, LocatorLimits},
};

pub(super) fn load(
    generation: &Generation,
    type_id: u32,
    group: Option<u32>,
    limits: LocatorLimits,
    cancel: &AtomicBool,
) -> external_cas_assets::Result<Vec<AuthenticatedLocator>> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AssetError::Cancelled);
    }
    let connection = generation.connection.lock().map_err(asset_error)?;
    let tx = connection.unchecked_transaction().map_err(asset_error)?;
    generation.check(&tx)?;
    let progress = ProgressGuard::new(&tx, cancel);
    let sql = if group.is_some() {
        "SELECT package_index,entry_index,key_group,key_instance FROM resource_locator WHERE key_type=?1 AND key_group=?2 ORDER BY package_index,entry_index"
    } else {
        "SELECT package_index,entry_index,key_group,key_instance FROM resource_locator WHERE key_type=?1 ORDER BY package_index,entry_index"
    };
    let mut statement = tx.prepare_cached(sql).map_err(asset_error)?;
    let mut values = vec![rusqlite::types::Value::Integer(type_id as i64)];
    if let Some(group) = group {
        values.push(rusqlite::types::Value::Integer(group as i64))
    }
    let mut rows = statement
        .query(rusqlite::params_from_iter(values))
        .map_err(asset_error)?;
    let mut expected = Vec::<(ResourceKey, Provider)>::new();
    let mut previous = None;
    while let Some(row) = rows.next().map_err(|e| {
        if cancel.load(Ordering::Relaxed) {
            AssetError::Cancelled
        } else {
            asset_error(e)
        }
    })? {
        if cancel.load(Ordering::Relaxed) {
            return Err(AssetError::Cancelled);
        }
        let package: i64 = row.get(0).map_err(asset_error)?;
        let ordinal: i64 = row.get(1).map_err(asset_error)?;
        if package < 0
            || package as usize >= generation.sources.len()
            || ordinal < 0
            || ordinal as usize >= generation.descriptor_bounds[package as usize].0
        {
            return Err(asset_error(
                "namespace locator outside original package bounds",
            ));
        }
        let provider = Provider {
            package_index: package as usize,
            entry_index: ordinal as usize,
        };
        let order = (provider.package_index, provider.entry_index);
        if previous.is_some_and(|old| old >= order) {
            return Err(asset_error("namespace locator order/duplicate"));
        }
        previous = Some(order);
        let actual_group: u32 = row.get(2).map_err(asset_error)?;
        let instance = match row.get_ref(3).map_err(asset_error)? {
            rusqlite::types::ValueRef::Blob(bytes) if bytes.len() == 8 => {
                u64::from_le_bytes(bytes.try_into().unwrap())
            }
            _ => return Err(asset_error("namespace instance storage extent")),
        };
        let count = expected
            .len()
            .checked_add(1)
            .ok_or_else(|| asset_error("namespace locator count overflow"))?;
        // Includes SQL witnesses, output, per-package parser output, growth and
        // the public namespace's conservative key-map allocation allowance.
        let per = 2 * std::mem::size_of::<AuthenticatedLocator>()
            + std::mem::size_of::<(ResourceKey, Provider)>()
            + 192;
        limits.check(count, count)?;
        let bytes = count
            .checked_mul(per)
            .and_then(|v| v.checked_add(256 * 1024))
            .ok_or_else(|| asset_error("namespace locator budget overflow"))?;
        if bytes > limits.max_output_bytes {
            return Err(AssetError::Budget {
                requested: bytes as u64,
                limit: limits.max_output_bytes as u64,
            });
        }
        if expected.len() == expected.capacity() {
            expected
                .try_reserve_exact(256.min(limits.max_locators.saturating_sub(expected.len())))
                .map_err(|_| asset_error("namespace witness allocation"))?
        }
        expected.push((ResourceKey::new(type_id, actual_group, instance), provider));
    }
    drop(rows);
    drop(statement);
    let mut output = Vec::new();
    output
        .try_reserve_exact(expected.len())
        .map_err(|_| asset_error("namespace output allocation"))?;
    let mut position = 0usize;
    let mut descriptor=tx.prepare_cached("SELECT header,index_sha,entry_count,live_count,casp_count,length(raw_index),typeof(raw_index) FROM resource_package WHERE package_index=?1").map_err(asset_error)?;
    for index in 0..generation.sources.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(AssetError::Cancelled);
        }
        let start = position;
        while position < expected.len() && expected[position].1.package_index == index {
            position += 1
        }
        let (header, index_sha, count, live, casp, index_size, kind): (
            Vec<u8>,
            Vec<u8>,
            i64,
            i64,
            i64,
            i64,
            String,
        ) = descriptor
            .query_row([index as i64], |row| {
                let header = match row.get_ref(0)? {
                    rusqlite::types::ValueRef::Blob(bytes) if bytes.len() == 96 => bytes.to_vec(),
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                let sha = match row.get_ref(1)? {
                    rusqlite::types::ValueRef::Blob(bytes) if bytes.len() == 32 => bytes.to_vec(),
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                Ok((
                    header,
                    sha,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .map_err(asset_error)?;
        let bounds = generation.descriptor_bounds[index];
        if count < 0
            || live < 0
            || casp < 0
            || (count as usize, live as usize, casp as usize) != bounds
            || index_sha.as_slice() != generation.index_hashes[index]
            || kind != "blob"
            || !(0..=512 * 1024 * 1024).contains(&index_size)
        {
            return Err(asset_error("namespace package descriptor changed"));
        }
        let mut blob = tx
            .blob_open(
                rusqlite::MAIN_DB,
                "resource_package",
                "raw_index",
                index as i64,
                true,
            )
            .map_err(asset_error)?;
        if blob.size() as i64 != index_size {
            return Err(asset_error("namespace index BLOB extent changed"));
        }
        let projected = project_authenticated_index(
            &header,
            &mut blob,
            generation.sources[index].1.size,
            generation.index_hashes[index],
            type_id,
            group,
            position - start,
            cancel,
        )
        .map_err(|error| match error {
            AssetError::Budget { .. } => {
                asset_error("namespace raw index contains matching rows omitted from SQL")
            }
            other => other,
        })?;
        if projected.total_count as usize != bounds.0
            || projected.live_count as usize != bounds.1
            || projected.casp_count as usize != bounds.2
            || projected.index_size as i64 != index_size
            || projected.entries.len() != position - start
        {
            return Err(asset_error("namespace raw index summary/coverage differs"));
        }
        for (entry, (key, provider)) in projected
            .entries
            .into_iter()
            .zip(&expected[start..position])
        {
            if entry.key != *key || entry.ordinal as usize != provider.entry_index {
                return Err(asset_error(
                    "namespace SQL locator differs from authenticated raw index",
                ));
            }
            output.push(AuthenticatedLocator {
                provider: *provider,
                entry,
            });
        }
    }
    if position != expected.len() {
        return Err(asset_error("namespace package inventory changed"));
    }
    drop(descriptor);
    drop(progress);
    generation.check(&tx)?;
    tx.commit().map_err(asset_error)?;
    generation.check(&connection)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(AssetError::Cancelled);
    }
    Ok(output)
}
