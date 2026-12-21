//! Labels shared by the Standard window and the popover.
use crate::core::{
    command::Command,
    view_model::{RouteVm, SendVm},
};

pub fn source(route: &RouteVm) -> &str {
    match route.source.as_str() {
        "iPhone (Mac Audio Bridge)" if !route.input => "Dźwięk systemowy",
        s if s.starts_with("Default input:") || s == "Default input" => "Domyślne wejście",
        s => s,
    }
}

pub fn receiver(send: &SendVm) -> &str {
    send.receivers.iter().skip(1).find(|o| o.selected).map_or("Automatycznie", |o| o.label.as_str())
}

pub fn action(send: &SendVm, route: &RouteVm) -> String {
    match send.toggle_command {
        Command::SwitchBackOutput => "Przywróć poprzednie wyjście".into(),
        Command::UseIphoneOutput => "Użyj iPhone’a jako wyjścia".into(),
        Command::StopSending => "Zatrzymaj transmisję".into(),
        Command::StartSending if route.input => "Prześlij dźwięk z wejścia".into(),
        Command::StartSending => match route.receiver.as_str() {
            "Automatic" => "Prześlij na odbiornik".into(),
            "iPhone" => "Prześlij na iPhone’a".into(),
            name => format!("Prześlij na {name}"),
        },
        _ => send.toggle_label.clone(),
    }
}

use crate::core::command::Area;
pub(crate) fn area_icon(area: Area) -> &'static [u8] {
    match area {
        Area::Send => include_bytes!("../../assets/icons/route-wave.svg"),
        Area::Receive => include_bytes!("../../assets/icons/route-head.svg"),
        Area::Apps => include_bytes!("../../assets/icons/route-mix.svg"),
        Area::Devices => include_bytes!("../../assets/icons/route-mac.svg"),
        Area::Network => include_bytes!("../../assets/icons/route-net.svg"),
        Area::Activity => include_bytes!("../../assets/icons/route-time.svg"),
        Area::Settings => include_bytes!("../../assets/icons/route-gear.svg"),
    }
}
