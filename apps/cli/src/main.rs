//! `suite receive | send | list`.
//!
//! Arguments are parsed by hand (std only): a handful of flags, no need for
//! a parser crate.

mod bt_idle;
mod identity;
mod list;
mod peer;
mod receive;

use std::path::PathBuf;
use std::process::ExitCode;

use bridge_core::JitterLatencyMode;
use receive::ReceiveOptions;

const USAGE_HEAD: &str = "usage:
  suite list [--devices] [--seconds S]
      Macs (_macaudiosrc._tcp) and receivers (_macaudiobridge._udp) on the
      network, or the output devices (* = default).
  suite receive [--name N] [--device D] [--latency low|balanced|safe] [--expensive]
                [--source <Mac name | host:port>] [--log-dir DIR] [--volume 0..1]
      Play a Mac's audio here. Without --source the first Mac found gets a
      hello and its menu decides; --source also sends connect.
  suite bt-idle [--minutes N] [--grace S] [--exclude NAME]... [--dry-run]
      macOS: disconnect Bluetooth headphones after N minutes (default 10) of
      output silence, with an S-second warning (default 30). --exclude skips
      devices whose name contains NAME. --dry-run only logs the disconnect.
  suite send
      The desktop sender (milestone M3).
";

fn usage() -> String {
    format!("{USAGE_HEAD}{}", peer::USAGE)
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("suite: {message}\n\n{}", usage());
    ExitCode::from(64)
}

/// Pulls the value of `--flag value` (or `--flag=value`).
fn value(flag: &str, inline: Option<String>, rest: &mut impl Iterator<Item = String>) -> Result<String, String> {
    inline.or_else(|| rest.next()).ok_or_else(|| format!("{flag} needs a value"))
}

fn parse_receive(args: impl Iterator<Item = String>) -> Result<ReceiveOptions, String> {
    let mut options = ReceiveOptions::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, v)) if flag.starts_with("--") => (flag.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        match flag.as_str() {
            "--name" => options.name = Some(value(&flag, inline, &mut args)?),
            "--device" => options.device = Some(value(&flag, inline, &mut args)?),
            "--latency" => {
                options.latency = match value(&flag, inline, &mut args)?.as_str() {
                    "low" => JitterLatencyMode::Low,
                    "balanced" => JitterLatencyMode::Balanced,
                    "safe" => JitterLatencyMode::Safe,
                    other => return Err(format!("unknown latency \"{other}\" (low, balanced, safe)")),
                }
            }
            "--expensive" => options.expensive = true,
            "--source" => options.source = Some(value(&flag, inline, &mut args)?),
            "--log-dir" => options.log_dir = Some(PathBuf::from(value(&flag, inline, &mut args)?)),
            "--volume" => {
                let text = value(&flag, inline, &mut args)?;
                options.volume = match text.parse::<f32>() {
                    Ok(v) if (0.0..=1.0).contains(&v) => v,
                    _ => return Err(format!("--volume takes 0..1, not \"{text}\"")),
                };
            }
            other => return Err(format!("unknown option \"{other}\"")),
        }
    }
    Ok(options)
}

fn parse_bt_idle(args: impl Iterator<Item = String>) -> Result<bt_idle::BtIdleOptions, String> {
    let mut options = bt_idle::BtIdleOptions::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, v)) if flag.starts_with("--") => (flag.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        match flag.as_str() {
            "--minutes" => {
                let text = value(&flag, inline, &mut args)?;
                options.minutes = text.parse::<f64>().ok().filter(|m| m.is_finite() && *m > 0.0).ok_or(format!("bad --minutes \"{text}\""))?;
            }
            "--grace" => {
                let text = value(&flag, inline, &mut args)?;
                options.grace_seconds = text.parse::<f64>().ok().filter(|g| g.is_finite() && *g >= 0.0).ok_or(format!("bad --grace \"{text}\""))?;
            }
            "--exclude" => options.exclude.push(value(&flag, inline, &mut args)?),
            "--dry-run" => options.dry_run = true,
            other => return Err(format!("unknown option \"{other}\"")),
        }
    }
    Ok(options)
}

fn run_list(args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut devices = false;
    let mut seconds = 3.0;
    let mut args = args;
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, v)) if flag.starts_with("--") => (flag.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        match flag.as_str() {
            "--devices" => devices = true,
            "--seconds" => {
                let text = value(&flag, inline, &mut args)?;
                seconds = text.parse::<f64>().ok().filter(|s| *s > 0.0).ok_or(format!("bad --seconds \"{text}\""))?;
            }
            other => return Err(format!("unknown option \"{other}\"")),
        }
    }
    if devices {
        list::devices()
    } else {
        list::services(seconds)
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let result = match command.as_str() {
        "list" => run_list(args),
        "receive" => match parse_receive(args) {
            Ok(options) => receive::run(options),
            Err(message) => return usage_error(&message),
        },
        "peer" => match peer::parse(args) {
            Ok(command) => peer::run(command),
            Err(message) => return usage_error(&message),
        },
        "bt-idle" => match parse_bt_idle(args) {
            Ok(options) => bt_idle::run(options),
            Err(message) => return usage_error(&message),
        },
        "send" => {
            eprintln!("suite send: the desktop sender is milestone M3");
            return ExitCode::from(2);
        }
        "help" | "--help" | "-h" => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        "" => return usage_error("missing command"),
        other => return usage_error(&format!("unknown command \"{other}\"")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) if message.starts_with("unknown option") || message.starts_with("bad --") => usage_error(&message),
        Err(message) => {
            eprintln!("suite: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<ReceiveOptions, String> {
        parse_receive(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn receive_flags_parse() {
        let options = parse(&[
            "--name",
            "Desk",
            "--device=USB DAC",
            "--latency",
            "low",
            "--expensive",
            "--source",
            "studio:49001",
            "--log-dir",
            "/tmp/x",
            "--volume",
            "0.5",
        ])
        .unwrap();
        assert_eq!(options.name.as_deref(), Some("Desk"));
        assert_eq!(options.device.as_deref(), Some("USB DAC"));
        assert_eq!(options.latency, JitterLatencyMode::Low);
        assert!(options.expensive);
        assert_eq!(options.source.as_deref(), Some("studio:49001"));
        assert_eq!(options.log_dir, Some(PathBuf::from("/tmp/x")));
        assert_eq!(options.volume, 0.5);
    }

    #[test]
    fn bt_idle_flags_parse() {
        let parse = |a: &[&str]| parse_bt_idle(a.iter().map(|s| s.to_string()));
        let o = parse(&["--minutes", "1.5", "--grace=10", "--exclude", "Sony", "--exclude=Buds", "--dry-run"]).unwrap();
        assert_eq!((o.minutes, o.grace_seconds, o.dry_run), (1.5, 10.0, true));
        assert_eq!(o.exclude, ["Sony", "Buds"]);
        assert_eq!(parse(&[]).unwrap(), bt_idle::BtIdleOptions::default());
        assert!(parse(&["--minutes", "0"]).is_err());
        assert!(parse(&["--grace", "-1"]).is_err());
        assert!(parse(&["--exclude"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
    }

    #[test]
    fn receive_rejects_bad_values() {
        assert!(parse(&["--latency", "fast"]).is_err());
        assert!(parse(&["--volume", "2"]).is_err());
        assert!(parse(&["--name"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert_eq!(parse(&[]).unwrap(), ReceiveOptions::default());
    }
}
