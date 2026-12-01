//! Browses a service type and prints resolved and removed instances.
//!
//! `cargo run -p discovery --features mdns --example browse [type] [seconds]`
//!
//! Default type is the Mac sender's `_macaudiosrc._tcp`. To test without a
//! Mac sender: `dns-sd -R test _macaudiosrc._tcp local. 49001 v=5`.

use std::time::{Duration, Instant};

use discovery::{Discovery, MdnsDiscovery, SOURCE_SERVICE_TYPE};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let service_type = args.next().unwrap_or_else(|| SOURCE_SERVICE_TYPE.to_string());
    let seconds: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(10);

    let discovery = MdnsDiscovery::new()?;
    let events = discovery.browse(&service_type)?;
    println!("browsing {service_type} for {seconds} s");
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(event) => println!("{event:?}"),
            Err(_) => break,
        }
    }
    Ok(())
}
