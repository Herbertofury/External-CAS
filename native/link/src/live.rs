// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional standalone client for a user-paired, same-account Sims profile.
use crate::{
    Capabilities, LinkError, Result, RuntimeSession, SelectionTicket, SimIdentity, Snapshot,
    protocol::{ControlMessage, DEFAULT_MAX_FRAME, new_nonce},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PROFILE_FOLDER: &str = "ExternalCAS-Live";
const VERSION: u32 = 1;
const REQUEST_LIMIT: usize = 64 * 1024;
const RESPONSE_LIMIT: usize = DEFAULT_MAX_FRAME + 1024;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSelection {
    pub session: RuntimeSession,
    pub capabilities: Capabilities,
    pub sequence: u64,
    pub identity: Option<SimIdentity>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedSnapshot {
    pub selection: LiveSelection,
    pub snapshot: Snapshot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pairing {
    protocol: u32,
    session_nonce: [u8; 16],
}

#[derive(Serialize)]
struct Request<'a> {
    protocol: u32,
    session_nonce: [u8; 16],
    request_id: &'a str,
    expires_unix_ms: u64,
    message: &'a ControlMessage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    protocol: u32,
    session_nonce: [u8; 16],
    request_id: String,
    message: ControlMessage,
}

pub struct ProfileLiveClient {
    directory: PathBuf,
    pub(crate) session_nonce: [u8; 16],
    timeout: Duration,
}

impl ProfileLiveClient {
    /// Open only the explicitly selected profile and session reported in the game.
    /// The profile is a trusted same-account directory. The nonce identifies the
    /// game run and does not authenticate other software running as that account.
    pub fn open(profile: &Path, session_nonce: [u8; 16], timeout: Duration) -> Result<Self> {
        if session_nonce == [0; 16]
            || !(Duration::from_millis(250)..=Duration::from_secs(10)).contains(&timeout)
        {
            return Err(LinkError::Invalid("Live session nonce or timeout".into()));
        }
        let profile = std::path::absolute(profile)?;
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};
            if !matches!(
                profile.components().next(),
                Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            ) {
                return Err(LinkError::Invalid(
                    "The Live relay requires a local drive profile".into(),
                ));
            }
        }
        let client = Self {
            directory: profile.join(PROFILE_FOLDER).join(to_hex(&session_nonce)),
            session_nonce,
            timeout,
        };
        client.check_pairing()?;
        Ok(client)
    }

    pub fn selection(&self) -> Result<LiveSelection> {
        let ControlMessage::SelectionState {
            session,
            capabilities,
            sequence,
            identity,
        } = self.request(&ControlMessage::ReadSelection)?
        else {
            return Err(LinkError::Invalid("Expected a Live selection reply".into()));
        };
        if session.nonce != self.session_nonce
            || session.game_build.is_empty()
            || session.adapter_build.is_empty()
            || session.game_build != capabilities.game_build
            || session.adapter_build != capabilities.adapter_build
            || session.save.lineage == [0; 32]
            || sequence == 0
        {
            return Err(LinkError::Stale(
                "Pairing, selection sequence or Live build changed".into(),
            ));
        }
        if let Some(identity) = &identity {
            identity.validate()?;
            if identity.save != session.save {
                return Err(LinkError::Stale("Live Sim save changed".into()));
            }
        }
        Ok(LiveSelection {
            session,
            capabilities,
            sequence,
            identity,
        })
    }

    pub fn selected_snapshot(&self, expected_sim: Option<u64>) -> Result<SelectedSnapshot> {
        let selection = self.selection()?;
        let identity = selection
            .identity
            .clone()
            .ok_or_else(|| LinkError::Unsupported("Select a Sim in Live mode".into()))?;
        if expected_sim.is_some_and(|id| id != identity.sim_id) {
            return Err(LinkError::Stale(
                "The selected Live Sim differs from the requested Sim".into(),
            ));
        }
        self.snapshot_for_selection(selection)
    }

    /// Reuses a selection observed by the caller, rejecting intervening changes
    /// even if the same Sim was selected again before the request reached Live.
    pub fn snapshot_for_selection(&self, selection: LiveSelection) -> Result<SelectedSnapshot> {
        if selection.session.nonce != self.session_nonce || selection.sequence == 0 {
            return Err(LinkError::Stale("Live selection session changed".into()));
        }
        let identity = selection
            .identity
            .clone()
            .ok_or_else(|| LinkError::Unsupported("Select a Sim in Live mode".into()))?;
        identity.validate()?;
        if selection.session.save != identity.save {
            return Err(LinkError::Stale("Live selection save changed".into()));
        }
        let random = new_nonce()?;
        let ticket = SelectionTicket {
            session_nonce: self.session_nonce,
            navigation_epoch: selection.sequence,
            request_id: u64::from_be_bytes(random[..8].try_into().unwrap()),
            identity,
        };
        let reply = self.request(&ControlMessage::SelectedSnapshotRequest {
            ticket: ticket.clone(),
            selection_sequence: selection.sequence,
        })?;
        let ControlMessage::Snapshot {
            ticket: echoed,
            snapshot,
            origin_operation: None,
        } = reply
        else {
            return Err(LinkError::Invalid("Expected a Live snapshot reply".into()));
        };
        if echoed != ticket || snapshot.identity != ticket.identity {
            return Err(LinkError::Stale(
                "Live snapshot identity or ticket changed".into(),
            ));
        }
        snapshot.validate()?;
        Ok(SelectedSnapshot {
            selection,
            snapshot,
        })
    }

    fn check_pairing(&self) -> Result<()> {
        let bytes =
            bounded_read(&self.directory.join("session.json"), REQUEST_LIMIT).map_err(|error| {
                match error {
                    LinkError::Io(io) if io.kind() == io::ErrorKind::NotFound => LinkError::Stale(
                        "No paired Live relay in this profile. Check externalcas.link.status."
                            .into(),
                    ),
                    other => other,
                }
            })?;
        let document: Pairing = serde_json::from_slice(&bytes)?;
        if document.protocol != VERSION || document.session_nonce != self.session_nonce {
            return Err(LinkError::Stale("Live relay pairing changed".into()));
        }
        Ok(())
    }

    pub(crate) fn request(&self, message: &ControlMessage) -> Result<ControlMessage> {
        self.check_pairing()?;
        let request_id = to_hex(&new_nonce()?);
        let deadline = Instant::now() + self.timeout;
        let expires_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| LinkError::Invalid("Clock before the Unix epoch".into()))?
            .saturating_add(self.timeout)
            .as_millis()
            .try_into()
            .map_err(|_| LinkError::Invalid("Live request deadline".into()))?;
        let queued = self.directory.join(format!("{request_id}.request.json"));
        let reply = self.directory.join(format!("{request_id}.response.json"));
        let bytes = serde_json::to_vec(&Request {
            protocol: VERSION,
            session_nonce: self.session_nonce,
            request_id: &request_id,
            expires_unix_ms,
            message,
        })?;
        if bytes.len() > REQUEST_LIMIT {
            return Err(LinkError::Budget("Live request bytes".into()));
        }
        publish(&queued, &bytes)?;
        loop {
            match bounded_read(&reply, RESPONSE_LIMIT) {
                Ok(bytes) => {
                    let response: Response = serde_json::from_slice(&bytes)?;
                    if response.protocol != VERSION
                        || response.session_nonce != self.session_nonce
                        || response.request_id != request_id
                    {
                        return Err(LinkError::Stale(
                            "Live response pairing or request changed".into(),
                        ));
                    }
                    fs::remove_file(&reply)?;
                    if let ControlMessage::Refused { reason, .. } = response.message {
                        return Err(LinkError::Unsupported(reason));
                    }
                    return Ok(response.message);
                }
                Err(LinkError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                // A claimed request may already be executing. Do not unclaim or replay it.
                let _ = fs::remove_file(&queued);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "No Live reply before the deadline. Check externalcas.link.status.",
                )
                .into());
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
}

pub(crate) fn bounded_read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    check_parents(path)?;
    check_metadata(&fs::symlink_metadata(path)?, false)?;
    let mut file = File::open(path)?;
    check_metadata(&file.metadata()?, false)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(LinkError::Budget("Live relay file bytes".into()));
    }
    Ok(bytes)
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    check_parents(path)?;
    let temporary = path.with_extension("part");
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let published = written.and_then(|()| fs::rename(&temporary, path));
    if published.is_err() {
        let _ = fs::remove_file(temporary);
    }
    Ok(published?)
}

pub(crate) fn check_parents(path: &Path) -> Result<()> {
    let mut ancestors = path.ancestors().skip(1).collect::<Vec<_>>();
    ancestors.reverse();
    for parent in ancestors {
        check_metadata(&fs::symlink_metadata(parent)?, true)?;
    }
    Ok(())
}

pub(crate) fn check_metadata(metadata: &fs::Metadata, directory: bool) -> Result<()> {
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = metadata.is_symlink();
    if reparse
        || !(if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        })
    {
        return Err(LinkError::Invalid(
            "Live relay requires ordinary files and directories without reparse points".into(),
        ));
    }
    Ok(())
}

pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(value, "{byte:02x}").expect("write to String");
    }
    value
}

pub fn parse_hex<const N: usize>(value: &str) -> Result<[u8; N]> {
    if value.len() != N * 2 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(LinkError::Invalid(
            "Expected exact hexadecimal identity".into(),
        ));
    }
    let mut output = [0; N];
    for (index, byte) in output.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .expect("validated hexadecimal");
    }
    Ok(output)
}
