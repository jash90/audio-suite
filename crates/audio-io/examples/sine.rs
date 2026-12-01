//! Plays a 440 Hz sine on the default output for 2 s through the SPSC ring.
//!
//! `cargo run -p audio-io --features cpal --example sine [device name]`

use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::{default_output_device_name, output_device_names, AudioSink, CpalSink, StreamCounters};
use bridge_core::spsc::spsc_ring;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("output devices: {:?}", output_device_names()?);
    println!("default output: {:?}", default_output_device_name());

    let mut sink = match std::env::args().nth(1) {
        Some(name) => CpalSink::named(name),
        None => CpalSink::default_output(),
    };
    let config = sink.config()?;
    println!("opening {config:?}");

    let rate = config.sample_rate as f64;
    // 200 ms of stereo; the producer keeps about 100 ms buffered.
    let (mut producer, consumer) = spsc_ring((rate * 0.2) as usize * 2);
    let target_fill = (rate * 0.1) as usize * 2;
    let mut phase = 0.0f64;
    let step = 440.0 * std::f64::consts::TAU / rate;
    let mut chunk = vec![0.0f32; 256 * 2];
    let mut fill = |producer: &mut bridge_core::spsc::SpscProducer| {
        while producer.available_to_read() < target_fill {
            for frame in chunk.chunks_exact_mut(2) {
                let s = (phase.sin() * 0.2) as f32;
                phase = (phase + step) % std::f64::consts::TAU;
                frame[0] = s;
                frame[1] = s;
            }
            producer.write(&chunk);
        }
    };
    fill(&mut producer);

    let counters = Arc::new(StreamCounters::default());
    let opened = sink.start(consumer, counters.clone())?;
    println!("started {opened:?}");
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        fill(&mut producer);
        std::thread::sleep(Duration::from_millis(5));
    }
    let ring_back = sink.stop();
    println!("stopped, ring returned: {}", ring_back.is_some());
    println!("counters: {:?}", counters.snapshot());
    Ok(())
}
