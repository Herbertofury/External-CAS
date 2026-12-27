// SPDX-License-Identifier: GPL-3.0-or-later
use external_cas_link::{
    LinkError, Result,
    cas::{
        CasColorReview, CasDraftBinding, CasDraftOrigin, CasObservationState, CasPartKey,
        ProfileCasClient,
    },
    live::{parse_hex, to_hex},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

const USAGE: &str = "\
external-cas-cas pair --profile PATH
external-cas-cas observe|watch --profile PATH --session NONCE [--timeout-ms MS]
external-cas-cas bind --profile PATH --session NONCE --target TARGET_JSON --origin tray|save|live --source-revision SHA256
external-cas-cas prepare-color --profile PATH --session NONCE --binding BINDING_JSON --part HEX --body-type N --layer N --before HEX --after HEX
external-cas-cas apply-color --profile PATH --session NONCE --plan PLAN_JSON --review SHA256

observe and watch emit JSON snapshots. A publisher must have an already active game CAS owner.";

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
    let command = args.next().unwrap_or_else(|| "--help".into());
    if command == "--help" || command == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let command = command
        .into_string()
        .map_err(|_| invalid("Expected command name"))?;
    let mut options = Options::default();
    while let Some(key) = args.next() {
        let key = key
            .into_string()
            .map_err(|_| invalid("Expected option name"))?;
        let value = args.next().ok_or_else(|| invalid("Missing option value"))?;
        if options.0.insert(key, value).is_some() {
            return Err(invalid("Repeated option"));
        }
    }
    let profile = options.path("--profile")?;
    if command == "pair" {
        options.finish()?;
        return print_json(
            &serde_json::json!({"session": to_hex(&ProfileCasClient::invite(&profile)?)}),
        );
    }
    let session = parse_hex::<16>(&options.text("--session")?)?;
    let client = ProfileCasClient::open(&profile, session)?;
    match command.as_str() {
        "observe" => {
            options.finish()?;
            print_json(&client.observe()?)
        }
        "watch" => {
            let timeout = options.0.remove("--timeout-ms").map(number).transpose()?;
            options.finish()?;
            let mut stream = client.watch()?;
            if let Some(current) = stream.current() {
                print_json(current)?;
                if current.state == CasObservationState::Closed {
                    return Ok(());
                }
            }
            loop {
                match stream.wait_next(Duration::from_millis(timeout.unwrap_or(3_600_000)))? {
                    Some(change) => {
                        print_json(change)?;
                        if change.state == CasObservationState::Closed {
                            break;
                        }
                    }
                    None if timeout.is_some() => break,
                    None => {}
                }
            }
            Ok(())
        }
        "bind" => {
            let expected = read_json(options.path("--target")?)?;
            let origin = match options.text("--origin")?.as_str() {
                "tray" => CasDraftOrigin::Tray,
                "save" => CasDraftOrigin::Save,
                "live" => CasDraftOrigin::Live,
                _ => return Err(invalid("Expected tray, save, or live draft origin")),
            };
            let source_revision = parse_hex::<32>(&options.text("--source-revision")?)?;
            options.finish()?;
            print_json(
                &client
                    .observe()?
                    .bind_draft(&expected, origin, source_revision)?,
            )
        }
        "prepare-color" => {
            let binding: CasDraftBinding = read_json(options.path("--binding")?)?;
            let part = CasPartKey {
                part_key: packed(&options.text("--part")?)?,
                body_type: options.u32("--body-type")?,
                layer: options.u32("--layer")?,
            };
            let before = packed(&options.text("--before")?)?;
            let after = packed(&options.text("--after")?)?;
            options.finish()?;
            let plan = client
                .observe()?
                .prepare_color(binding, part, before, after)?;
            print_json(&serde_json::json!({"review": to_hex(&plan.review_sha256), "plan": plan}))
        }
        "apply-color" => {
            let plan: CasColorReview = read_json(options.path("--plan")?)?;
            let confirmed = parse_hex::<32>(&options.text("--review")?)?;
            options.finish()?;
            client.apply_color(&plan, confirmed)
        }
        _ => Err(invalid("Unknown CAS command")),
    }
}

fn packed(text: &str) -> Result<u64> {
    Ok(u64::from_be_bytes(parse_hex::<8>(
        text.strip_prefix("0x").unwrap_or(text),
    )?))
}

fn number(value: OsString) -> Result<u64> {
    value
        .into_string()
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| invalid("Expected an unsigned integer"))
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: PathBuf) -> Result<T> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("Expected a regular JSON file"));
    }
    let mut bytes = Vec::new();
    file.take(32_769).read_to_end(&mut bytes)?;
    if bytes.len() > 32_768 {
        return Err(LinkError::Budget("CAS review JSON file".into()));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn invalid(reason: &str) -> LinkError {
    LinkError::Invalid(format!("{reason}\n{USAGE}"))
}

#[derive(Default)]
struct Options(BTreeMap<String, OsString>);

impl Options {
    fn path(&mut self, key: &str) -> Result<PathBuf> {
        self.0
            .remove(key)
            .map(PathBuf::from)
            .ok_or_else(|| invalid(&format!("Missing {key}")))
    }
    fn text(&mut self, key: &str) -> Result<String> {
        self.0
            .remove(key)
            .and_then(|v| v.into_string().ok())
            .ok_or_else(|| invalid(&format!("Missing or malformed {key}")))
    }
    fn u32(&mut self, key: &str) -> Result<u32> {
        self.text(key)?
            .parse()
            .map_err(|_| invalid(&format!("Expected unsigned integer {key}")))
    }
    fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("Unsupported option"))
        }
    }
}
