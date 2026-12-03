# macbook-motion

Read the Apple Silicon MacBook **accelerometer and gyroscope** from Rust, in a normal user process:
no root, no entitlement, no privacy prompt, no dependencies.

```rust
let stream = macbook_motion::start(|s: &macbook_motion::Sample| {
    println!("t={:.2}s accel={:?} g, gyro={:?} deg/s", s.t, s.accel, s.gyro);
});
match stream {
    Some(_stream) => std::thread::sleep(std::time::Duration::from_secs(5)), // dropping it stops it
    None => eprintln!("no motion sensor on this Mac"),
}
```

```sh
cargo run --example print   # tilt or shake the laptop while it runs
```

```
  0.20s  accel +0.039 -0.035 -1.001 g   gyro   -0.31   -0.79   -0.79 deg/s
  0.40s  accel +0.039 -0.037 -0.999 g   gyro   +0.61   +0.31   +0.37 deg/s
```

## How it works

1. **Wake the sensors.** They sit behind the `AppleSPUHIDDriver` service and report nothing until that service
   gets three I/O Registry properties: `SensorPropertyReportingState = 1`, `SensorPropertyPowerState = 1` and
   `ReportInterval = 20000` (microseconds, 50 Hz). Any process may set them.
2. **Open them as HID devices** with `IOHIDManager`: Apple's vendor usage page `0xFF00`, usage `3` for the
   accelerometer and `9` for the gyroscope.
3. **Decode the 22-byte input report:** x, y, z are little-endian `i32` at byte offsets 6, 10 and 14, in units of
   1/65536 (g for the accelerometer, degrees per second for the gyroscope). `decode_report` does this and is
   unit-tested on any OS.

A dedicated thread owns the devices and runs their callbacks on its own run loop, so your main loop never wakes for
the ~50 reports a second.

Axes, in the laptop base: x to the user's right, y away from the user, z up out of the keyboard. A laptop lying
flat reads about `[0, 0, -1]` g.

## Support

- Apple Silicon MacBooks (Air and Pro). Tested on an Apple Silicon MacBook with macOS 27.
- On desktop Macs, Intel Macs and other operating systems `start` returns `None`; the crate still builds there.
- The sensor and report layout are undocumented. This reflects what the hardware does today and may break on a
  future macOS.

## Where it comes from

Extracted from [ChillDesk](https://chilldesk.app), a painted winter village that lives behind the desktop icons on
macOS and Windows: shake the MacBook and the village gets a blizzard, tilt it and the snow drifts downhill. The
write-up: [Reading the MacBook accelerometer from Rust, without root or a permission
prompt](https://dev.to/nothink_5df5c6106cd93acbd/reading-the-macbook-accelerometer-from-rust-without-root-or-a-permission-prompt-cce).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
