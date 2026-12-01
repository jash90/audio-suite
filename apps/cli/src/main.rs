//! `suite receive | send | list`.

fn main() {
    let command = std::env::args().nth(1).unwrap_or_default();
    match command.as_str() {
        "receive" | "list" => {
            eprintln!("suite {command}: not wired yet");
            std::process::exit(2);
        }
        "send" => {
            eprintln!("suite send: the desktop sender is milestone M3");
            std::process::exit(2);
        }
        _ => {
            eprintln!("usage: suite <receive|send|list>");
            std::process::exit(64);
        }
    }
}
