//! Plays a 440 Hz sine on the default output for 2 s, generated inside the
//! device callback (a `RenderSource`).
//!
//! `cargo run -p audio-io --features cpal --example sine [device name]`

use std::sync::Arc;
use std::time::Duration;

use audio_io::{
    default_output_device_name, output_device_names, AudioSink, CpalSink, DeviceConfig, RenderSource, StreamCounters,
};

struct Sine {
    phase: f64,
    step: f64,
}

impl RenderSource for Sine {
    fn prepare(&mut self, config: &DeviceConfig) {
        self.step = 440.0 * std::f64::consts::TAU / f64::from(config.sample_rate);
    }

    fn render(&mut self, out: &mut [f32]) -> usize {
        for frame in out.as_chunks_mut::<2>().0 {
            let s = (self.phase.sin() * 0.2) as f32;
            self.phase = (self.phase + self.step) % std::f64::consts::TAU;
            frame[0] = s;
            frame[1] = s;
        }
        out.len() / 2
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("output devices: {:?}", output_device_names()?);
    println!("default output: {:?}", default_output_device_name());

    let mut sink = match std::env::args().nth(1) {
        Some(name) => CpalSink::named(name),
        None => CpalSink::default_output(),
    };
    println!("opening {:?}", sink.config()?);

    let counters = Arc::new(StreamCounters::default());
    let opened = sink.start(Box::new(Sine { phase: 0.0, step: 0.0 }), counters.clone())?;
    println!("started {opened:?}");
    std::thread::sleep(Duration::from_secs(2));
    let source_back = sink.stop();
    println!("stopped, source returned: {}", source_back.is_some());
    println!(
        "counters: {:?}, buffer {} frames, output latency {:?}, timing {:?}",
        counters.snapshot(),
        counters.last_callback_frames.load(std::sync::atomic::Ordering::Relaxed),
        counters.output_latency(),
        counters.timing()
    );
    Ok(())
}
