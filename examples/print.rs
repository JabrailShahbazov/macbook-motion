//! Prints the motion sensor stream for ten seconds. Tilt or shake the MacBook while it runs.
//!
//! ```sh
//! cargo run --example print
//! ```

use std::time::Duration;

fn main() {
    let mut count = 0u32;
    let stream = macbook_motion::start(move |s: &macbook_motion::Sample| {
        count += 1;
        // ~50 samples a second: print every 10th.
        if count % 10 == 0 {
            let [x, y, z] = s.accel;
            match s.gyro {
                Some([gx, gy, gz]) => println!(
                    "{:6.2}s  accel {x:+.3} {y:+.3} {z:+.3} g   gyro {gx:+7.2} {gy:+7.2} {gz:+7.2} deg/s",
                    s.t
                ),
                None => println!("{:6.2}s  accel {x:+.3} {y:+.3} {z:+.3} g", s.t),
            }
        }
    });
    let Some(_stream) = stream else {
        eprintln!("No MacBook motion sensor found (desktop Mac, Intel Mac or not macOS).");
        std::process::exit(1);
    };
    std::thread::sleep(Duration::from_secs(10));
}
