//! Advertises a test receiver the way the iPhone app does.
//!
//! `cargo run -p discovery --features mdns --example advertise [name] [seconds]`
//!
//! Check it from another shell (macOS):
//! `dns-sd -B _macaudiobridge._udp local.` and
//! `dns-sd -L "<name>" _macaudiobridge._udp local.`

use std::time::Duration;

use discovery::{Advertisement, Discovery, MdnsDiscovery, RECEIVER_SERVICE_TYPE};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let name = args.next().unwrap_or_else(|| "Audio Suite Test ZZ22".to_string());
    let seconds: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(10);

    let discovery = MdnsDiscovery::new()?;
    let handle = discovery.advertise(Advertisement {
        service_type: RECEIVER_SERVICE_TYPE.to_string(),
        instance_name: name,
        port: 49000,
        txt: vec![("v".to_string(), "4".to_string())],
    })?;
    print!("{}", discovery.status_report()?);
    println!("advertising {:?} on {RECEIVER_SERVICE_TYPE} port 49000 for {seconds} s", handle.instance_name());
    std::thread::sleep(Duration::from_secs(seconds));
    drop(handle);
    println!("withdrawn");
    Ok(())
}
