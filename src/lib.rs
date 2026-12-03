//! Read the Apple Silicon MacBook motion sensors (accelerometer and gyroscope) from a normal user
//! process: no root, no entitlement, no privacy prompt.
//!
//! The sensors sit in the laptop base, behind the `AppleSPUHIDDriver` service. They stay silent until
//! that service is told to report (`SensorPropertyReportingState`, `SensorPropertyPowerState`,
//! `ReportInterval`), which any process may do. Each sensor then streams 22-byte HID input reports on
//! Apple's vendor usage page `0xFF00` (usage 3: accelerometer, usage 9: gyroscope), with x, y, z as
//! little-endian `i32` at byte offsets 6, 10 and 14, in units of 1/65536.
//!
//! ```no_run
//! let stream = macbook_motion::start(|s: &macbook_motion::Sample| {
//!     println!("t={:.2}s accel={:?} g, gyro={:?} deg/s", s.t, s.accel, s.gyro);
//! });
//! match stream {
//!     Some(_stream) => std::thread::sleep(std::time::Duration::from_secs(5)), // dropping it stops it
//!     None => eprintln!("no motion sensor on this Mac"),
//! }
//! ```
//!
//! A dedicated thread owns the HID devices and runs their callbacks on its own run loop, so your main
//! loop never wakes for the ~50 reports per second. On machines without the sensor (desktop Macs, Intel
//! MacBooks, other operating systems) [`start`] returns `None`.
//!
//! The sensor and report layout are undocumented by Apple. This crate reflects what Apple Silicon
//! MacBooks do today and may stop working on a future macOS.
//!
//! Extracted from [ChillDesk](https://chilldesk.app), a live wallpaper where shaking the MacBook
//! starts a blizzard.

#![warn(missing_docs)]

/// One accelerometer reading, with the most recent gyroscope reading when there is one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    /// Seconds since the stream started (monotonic).
    pub t: f64,
    /// Apparent gravity in g, in the base frame: x to the user's right, y away from the user, z up out
    /// of the keyboard (about `[0, 0, -1]` when the laptop lies still on a table).
    pub accel: [f32; 3],
    /// Last gyroscope reading in degrees per second about the same axes, if the Mac has a gyroscope and
    /// it has reported yet.
    pub gyro: Option<[f32; 3]>,
}

/// Scale of the raw report values: 1/65536 g (accelerometer) or degree per second (gyroscope).
pub const SCALE: f32 = 1.0 / 65_536.0;

/// Decodes x, y, z from one raw sensor input report (little-endian `i32` at byte offsets 6, 10 and 14,
/// scaled by [`SCALE`]). Returns `None` for a report shorter than 18 bytes.
///
/// ```
/// let mut report = [0u8; 22];
/// report[14..18].copy_from_slice(&(-65_536i32).to_le_bytes());
/// assert_eq!(macbook_motion::decode_report(&report), Some([0.0, 0.0, -1.0]));
/// ```
pub fn decode_report(report: &[u8]) -> Option<[f32; 3]> {
    if report.len() < 18 {
        return None;
    }
    let at = |i: usize| i32::from_le_bytes([report[i], report[i + 1], report[i + 2], report[i + 3]]) as f32 * SCALE;
    Some([at(6), at(10), at(14)])
}

/// A running sensor stream. Dropping it stops the sensor thread (within about a second).
pub struct Stream {
    #[cfg(target_os = "macos")]
    _handle: macos::Handle,
}

/// Starts streaming samples to `on_sample`, which is called on a dedicated thread about 50 times a
/// second. Returns `None` when this machine has no MacBook motion sensor.
pub fn start(on_sample: impl FnMut(&Sample) + Send + 'static) -> Option<Stream> {
    #[cfg(target_os = "macos")]
    {
        macos::start(Box::new(on_sample)).map(|h| Stream { _handle: h })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = on_sample;
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::{Sample, decode_report};

    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    type IoObject = u32;

    const VENDOR_USAGE_PAGE: i32 = 0xFF00;
    const ACCEL_USAGE: i32 = 3;
    const GYRO_USAGE: i32 = 9;
    const CF_NUMBER_SINT32: CFIndex = 3;
    const CF_STRING_UTF8: u32 = 0x0800_0100;
    /// Report period asked of the sensors, in microseconds (50 Hz).
    const REPORT_INTERVAL_US: i32 = 20_000;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithCString(alloc: CFTypeRef, s: *const c_char, encoding: u32) -> CFTypeRef;
        fn CFDictionaryCreateMutable(
            alloc: CFTypeRef,
            capacity: CFIndex,
            keys: *const c_void,
            values: *const c_void,
        ) -> CFTypeRef;
        fn CFDictionarySetValue(dict: CFTypeRef, key: CFTypeRef, value: CFTypeRef);
        fn CFNumberCreate(alloc: CFTypeRef, kind: CFIndex, value: *const c_void) -> CFTypeRef;
        fn CFSetGetCount(set: CFTypeRef) -> CFIndex;
        fn CFSetGetValues(set: CFTypeRef, values: *mut CFTypeRef);
        fn CFRunLoopGetCurrent() -> CFTypeRef;
        fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, return_after_source: u8) -> i32;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFRunLoopDefaultMode: CFTypeRef;
    }

    type ReportCallback = unsafe extern "C" fn(
        context: *mut c_void,
        result: i32,
        sender: *mut c_void,
        kind: u32,
        report_id: u32,
        report: *mut u8,
        length: CFIndex,
    );

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const c_char) -> CFTypeRef;
        fn IOServiceGetMatchingServices(main_port: u32, matching: CFTypeRef, existing: *mut IoObject) -> i32;
        fn IOIteratorNext(iterator: IoObject) -> IoObject;
        fn IOObjectRelease(object: IoObject) -> i32;
        fn IORegistryEntrySetCFProperty(entry: IoObject, name: CFTypeRef, value: CFTypeRef) -> i32;
        fn IOHIDManagerCreate(alloc: CFTypeRef, options: u32) -> CFTypeRef;
        fn IOHIDManagerSetDeviceMatching(manager: CFTypeRef, matching: CFTypeRef);
        fn IOHIDManagerCopyDevices(manager: CFTypeRef) -> CFTypeRef;
        fn IOHIDDeviceOpen(device: CFTypeRef, options: u32) -> i32;
        fn IOHIDDeviceRegisterInputReportCallback(
            device: CFTypeRef,
            report: *mut u8,
            length: CFIndex,
            callback: ReportCallback,
            context: *mut c_void,
        );
        fn IOHIDDeviceScheduleWithRunLoop(device: CFTypeRef, run_loop: CFTypeRef, mode: CFTypeRef);
        fn IOHIDDeviceUnscheduleFromRunLoop(device: CFTypeRef, run_loop: CFTypeRef, mode: CFTypeRef);
    }

    /// One owned Core Foundation reference, released on drop.
    struct Owned(CFTypeRef);

    impl Owned {
        fn new(cf: CFTypeRef) -> Option<Self> {
            (!cf.is_null()).then_some(Self(cf))
        }

        fn string(s: &CStr) -> Option<Self> {
            // SAFETY: `s` is a valid NUL-terminated string; the result is owned (Create rule).
            Self::new(unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), CF_STRING_UTF8) })
        }

        fn number(value: i32) -> Option<Self> {
            // SAFETY: a valid pointer to an i32 of the stated kind; the result is owned (Create rule).
            Self::new(unsafe { CFNumberCreate(std::ptr::null(), CF_NUMBER_SINT32, (&raw const value).cast()) })
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: we own one reference to a non-null CF object.
            unsafe { CFRelease(self.0) }
        }
    }

    pub(super) struct Handle {
        stop: Arc<AtomicBool>,
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    /// State shared by the two report callbacks (both run on the sensor thread).
    struct Shared {
        start: Instant,
        gyro: Option<[f32; 3]>,
        on_sample: Box<dyn FnMut(&Sample) + Send>,
    }

    fn set_int(dict: CFTypeRef, key: &CStr, value: i32) {
        let (Some(k), Some(v)) = (Owned::string(key), Owned::number(value)) else { return };
        // SAFETY: `dict` is a mutable CF dictionary with CF-type callbacks, so it retains key and value.
        unsafe { CFDictionarySetValue(dict, k.0, v.0) }
    }

    /// Asks every SPU sensor service to power up and report at our interval.
    fn wake_sensors() {
        let props: [(&CStr, i32); 3] = [
            (c"SensorPropertyReportingState", 1),
            (c"SensorPropertyPowerState", 1),
            (c"ReportInterval", REPORT_INTERVAL_US),
        ];
        // SAFETY: IOKit registry calls on objects we own; the matching dictionary is consumed by the call.
        unsafe {
            let mut iter: IoObject = 0;
            let matching = IOServiceMatching(c"AppleSPUHIDDriver".as_ptr());
            if matching.is_null() || IOServiceGetMatchingServices(0, matching, &raw mut iter) != 0 {
                return;
            }
            loop {
                let service = IOIteratorNext(iter);
                if service == 0 {
                    break;
                }
                for (key, value) in props {
                    if let (Some(k), Some(v)) = (Owned::string(key), Owned::number(value)) {
                        IORegistryEntrySetCFProperty(service, k.0, v.0);
                    }
                }
                IOObjectRelease(service);
            }
            IOObjectRelease(iter);
        }
    }

    /// Opens every HID device with the vendor usage page and `usage`. Returns the device set, the open
    /// devices and their manager (the set and manager keep the device pointers alive).
    fn open_usage(usage: i32) -> Option<(Owned, Vec<CFTypeRef>, Owned)> {
        // SAFETY: plain IOKit/CF calls; created objects are wrapped in `Owned` and released on drop.
        unsafe {
            let manager = Owned::new(IOHIDManagerCreate(std::ptr::null(), 0))?;
            let matching = Owned::new(CFDictionaryCreateMutable(
                std::ptr::null(),
                0,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            ))?;
            set_int(matching.0, c"PrimaryUsagePage", VENDOR_USAGE_PAGE);
            set_int(matching.0, c"PrimaryUsage", usage);
            IOHIDManagerSetDeviceMatching(manager.0, matching.0);
            let set = Owned::new(IOHIDManagerCopyDevices(manager.0))?;
            let count = CFSetGetCount(set.0);
            if count < 1 {
                return None;
            }
            let mut all = vec![std::ptr::null(); count as usize];
            CFSetGetValues(set.0, all.as_mut_ptr());
            all.retain(|&d| IOHIDDeviceOpen(d, 0) == 0);
            (!all.is_empty()).then_some((set, all, manager))
        }
    }

    unsafe extern "C" fn on_accel(
        context: *mut c_void,
        result: i32,
        _sender: *mut c_void,
        _kind: u32,
        _id: u32,
        report: *mut u8,
        length: CFIndex,
    ) {
        if result != 0 || context.is_null() || report.is_null() || length <= 0 {
            return;
        }
        // SAFETY: `context` is the `Shared` owned by the sensor thread, alive while callbacks are
        // scheduled; `report` holds `length` bytes for the duration of the call.
        let (shared, bytes) =
            unsafe { (&mut *context.cast::<Shared>(), std::slice::from_raw_parts(report, length as usize)) };
        if let Some(accel) = decode_report(bytes) {
            let sample = Sample { t: shared.start.elapsed().as_secs_f64(), accel, gyro: shared.gyro };
            (shared.on_sample)(&sample);
        }
    }

    unsafe extern "C" fn on_gyro(
        context: *mut c_void,
        result: i32,
        _sender: *mut c_void,
        _kind: u32,
        _id: u32,
        report: *mut u8,
        length: CFIndex,
    ) {
        if result != 0 || context.is_null() || report.is_null() || length <= 0 {
            return;
        }
        // SAFETY: as in `on_accel`.
        let (shared, bytes) =
            unsafe { (&mut *context.cast::<Shared>(), std::slice::from_raw_parts(report, length as usize)) };
        if let Some(g) = decode_report(bytes) {
            shared.gyro = Some(g);
        }
    }

    pub(super) fn start(on_sample: Box<dyn FnMut(&Sample) + Send>) -> Option<Handle> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("macbook-motion".into())
            .spawn(move || run(on_sample, &flag, &ready_tx))
            .ok()?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Handle { stop }),
            _ => {
                stop.store(true, Ordering::Relaxed);
                None
            }
        }
    }

    fn run(on_sample: Box<dyn FnMut(&Sample) + Send>, stop: &AtomicBool, ready: &mpsc::Sender<bool>) {
        wake_sensors();
        let Some((_accel_set, accel, _accel_manager)) = open_usage(ACCEL_USAGE) else {
            let _ = ready.send(false);
            return;
        };
        let gyro = open_usage(GYRO_USAGE);
        let mut shared = Box::new(Shared { start: Instant::now(), gyro: None, on_sample });
        let context: *mut c_void = (&raw mut *shared).cast();
        let devices: Vec<(CFTypeRef, ReportCallback)> = accel
            .iter()
            .map(|&d| (d, on_accel as ReportCallback))
            .chain(gyro.iter().flat_map(|(_, g, _)| g.iter().map(|&d| (d, on_gyro as ReportCallback))))
            .collect();
        let mut buffers: Vec<Box<[u8; 64]>> = devices.iter().map(|_| Box::new([0u8; 64])).collect();
        // SAFETY: the devices are open and alive (their sets are held until the end of this function);
        // each has its own report buffer and the shared context, both of which outlive the scheduling.
        unsafe {
            let run_loop = CFRunLoopGetCurrent();
            for ((device, callback), buffer) in devices.iter().zip(buffers.iter_mut()) {
                IOHIDDeviceRegisterInputReportCallback(*device, buffer.as_mut_ptr(), 64, *callback, context);
                IOHIDDeviceScheduleWithRunLoop(*device, run_loop, kCFRunLoopDefaultMode);
            }
            let _ = ready.send(true);
            while !stop.load(Ordering::Relaxed) {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0, 0);
            }
            for (device, _) in &devices {
                IOHIDDeviceUnscheduleFromRunLoop(*device, run_loop, kCFRunLoopDefaultMode);
            }
        }
        drop(buffers);
        drop(shared);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(x: i32, y: i32, z: i32) -> [u8; 22] {
        let mut r = [0u8; 22];
        r[6..10].copy_from_slice(&x.to_le_bytes());
        r[10..14].copy_from_slice(&y.to_le_bytes());
        r[14..18].copy_from_slice(&z.to_le_bytes());
        r
    }

    #[test]
    fn flat_laptop_reads_minus_one_g_on_z() {
        assert_eq!(decode_report(&report(0, 0, -65_536)), Some([0.0, 0.0, -1.0]));
    }

    #[test]
    fn fractions_and_signs_are_kept() {
        let [x, y, z] = decode_report(&report(32_768, -16_384, 131_072)).unwrap();
        assert_eq!((x, y, z), (0.5, -0.25, 2.0));
    }

    #[test]
    fn short_reports_are_rejected() {
        assert_eq!(decode_report(&[0u8; 17]), None);
        assert!(decode_report(&[0u8; 18]).is_some());
    }

    #[test]
    fn bytes_outside_the_axes_are_ignored() {
        let mut r = report(65_536, 0, 0);
        r[..6].fill(0xAB);
        r[18..].fill(0xCD);
        assert_eq!(decode_report(&r), Some([1.0, 0.0, 0.0]));
    }
}
