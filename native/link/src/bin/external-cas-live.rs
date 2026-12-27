// SPDX-License-Identifier: GPL-3.0-or-later
use external_cas_link::{
    LinkError, Result,
    live::{DEFAULT_TIMEOUT, ProfileLiveClient, parse_hex, to_hex},
    tone_trial::ToneDirection,
};
use std::{collections::BTreeMap, env, ffi::OsString, io, path::PathBuf, process::ExitCode};

const USAGE: &str = "\
external-cas-live selection --profile PROFILE --session NONCE
external-cas-live snapshot --profile PROFILE --session NONCE [--sim-id ID]
external-cas-live prepare-tone --profile PROFILE --session NONCE --direction increase|decrease [--sim-id ID]
external-cas-live apply-tone|tone-status|rollback-tone --profile PROFILE --session NONCE --review SHA256

PROFILE is the Sims user-data directory. NONCE is printed by externalcas.link.start.
Tone trials require a paused disposable standalone game and explicit in-game review arming.
Results use JSON on stdout. Errors use stderr and a nonzero exit status.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let command = args
        .next()
        .unwrap_or_else(|| "--help".into())
        .into_string()
        .map_err(|_| invalid("Expected command name"))?;
    if command == "--help" || command == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut options = BTreeMap::<String, OsString>::new();
    while let Some(option) = args.next() {
        let name = option
            .into_string()
            .map_err(|_| invalid("Expected option name"))?;
        let value = args.next().ok_or_else(|| invalid("Missing option value"))?;
        if options.insert(name, value).is_some() {
            return Err(invalid("Duplicate option"));
        }
    }
    let profile = options
        .remove("--profile")
        .map(PathBuf::from)
        .ok_or_else(|| invalid("Missing --profile"))?;
    let session = parse_hex::<16>(&text(&mut options, "--session")?)?;
    let expected = options
        .remove("--sim-id")
        .map(|value| {
            value
                .into_string()
                .ok()
                .and_then(|id| id.parse::<u64>().ok())
                .filter(|id| *id != 0)
                .ok_or_else(|| invalid("--sim-id requires a nonzero unsigned integer"))
        })
        .transpose()?;
    if !matches!(command.as_str(), "snapshot" | "prepare-tone") && expected.is_some() {
        return Err(invalid("Unsupported option"));
    }
    let direction = if command == "prepare-tone" {
        Some(match text(&mut options, "--direction")?.as_str() {
            "increase" => ToneDirection::Increase,
            "decrease" => ToneDirection::Decrease,
            _ => return Err(invalid("Expected direction increase or decrease")),
        })
    } else {
        None
    };
    let review = if matches!(
        command.as_str(),
        "apply-tone" | "tone-status" | "rollback-tone"
    ) {
        Some(parse_hex::<32>(&text(&mut options, "--review")?)?)
    } else {
        None
    };
    if !options.is_empty() {
        return Err(invalid("Unsupported option"));
    }
    if !matches!(command.as_str(), "selection" | "snapshot")
        && direction.is_none()
        && review.is_none()
    {
        return Err(invalid("Unsupported command"));
    }
    let client = ProfileLiveClient::open(&profile, session, DEFAULT_TIMEOUT)?;
    let stdout = io::stdout().lock();
    match command.as_str() {
        "selection" => serde_json::to_writer(stdout, &client.selection()?)?,
        "snapshot" => serde_json::to_writer(stdout, &client.selected_snapshot(expected)?)?,
        _ => {
            let outcome = match (command.as_str(), direction, review) {
                ("prepare-tone", Some(direction), None) => {
                    let selected = client.selected_snapshot(expected)?;
                    client.prepare_tone_trial(&selected, direction)?
                }
                ("apply-tone", None, Some(review)) => client.apply_tone_trial(review)?,
                ("tone-status", None, Some(review)) => client.tone_trial_status(review)?,
                ("rollback-tone", None, Some(review)) => client.rollback_tone_trial(review)?,
                _ => return Err(invalid("Unsupported command")),
            };
            serde_json::to_writer(
                stdout,
                &serde_json::json!({
                    "review": to_hex(&outcome.plan.review_sha256),
                    "outcome": outcome,
                }),
            )?;
        }
    }
    println!();
    Ok(())
}

fn text(options: &mut BTreeMap<String, OsString>, name: &str) -> Result<String> {
    options
        .remove(name)
        .and_then(|value| value.into_string().ok())
        .ok_or_else(|| invalid(&format!("Missing or invalid {name}")))
}

fn invalid(reason: &str) -> LinkError {
    LinkError::Invalid(format!("{reason}\n{USAGE}"))
}
