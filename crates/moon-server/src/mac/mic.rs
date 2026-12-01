//! Client microphone on macOS: played into the "2moon Microphone" driver
//! (installer/macos/microphone, installed from the app) or else a virtual audio
//! cable (BlackHole, VB-Cable), made the default input during the stream.

use std::ffi::c_void;

use anyhow::{bail, Result};
use moon_media::cpal_io::{self, CpalOutput};
use moon_proto::audio::mic;
use objc2_core_foundation::CFString;
use tracing::{info, warn};

/// Duplex virtual devices, best first: what is played on them is recorded from them.
const DRIVERS: &[&str] = &["2moon microphone", "blackhole", "vb-cable"];

#[repr(C)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyData(obj: u32, addr: *const PropertyAddress, qsize: u32, qdata: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
    fn AudioObjectSetPropertyData(obj: u32, addr: *const PropertyAddress, qsize: u32, qdata: *const c_void, size: u32, data: *const c_void) -> i32;
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}
const SYSTEM_OBJECT: u32 = 1;
const DEFAULT_INPUT: PropertyAddress = PropertyAddress { selector: fourcc(b"dIn "), scope: fourcc(b"glob"), element: 0 };
const UID_TO_DEVICE: PropertyAddress = PropertyAddress { selector: fourcc(b"uidd"), scope: fourcc(b"glob"), element: 0 };

fn default_input() -> Option<u32> {
    let (mut id, mut size) = (0u32, 4u32);
    let st = unsafe { AudioObjectGetPropertyData(SYSTEM_OBJECT, &DEFAULT_INPUT, 0, std::ptr::null(), &mut size, &mut id as *mut u32 as *mut c_void) };
    (st == 0 && id != 0).then_some(id)
}

fn set_default_input(id: u32) -> Result<()> {
    let st = unsafe { AudioObjectSetPropertyData(SYSTEM_OBJECT, &DEFAULT_INPUT, 0, std::ptr::null(), 4, &id as *const u32 as *const c_void) };
    if st != 0 {
        bail!("cannot change the default input (CoreAudio error {st})");
    }
    Ok(())
}

/// The CoreAudio device id of the device with this UID.
fn device_by_uid(uid: &str) -> Option<u32> {
    let s = CFString::from_str(uid);
    let qualifier: *const CFString = &*s;
    let (mut id, mut size) = (0u32, 4u32);
    let st = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM_OBJECT,
            &UID_TO_DEVICE,
            std::mem::size_of::<*const CFString>() as u32,
            &qualifier as *const *const CFString as *const c_void,
            &mut size,
            &mut id as *mut u32 as *mut c_void,
        )
    };
    (st == 0 && id != 0).then_some(id)
}

/// The virtual cable; the previous default input is restored on drop.
pub struct VirtualMic {
    out: Option<CpalOutput>,
    device: u32,
    previous: Option<u32>,
}

impl VirtualMic {
    /// An installed virtual cable that can both play and record: (UID, name).
    pub fn find() -> Option<(String, String)> {
        let inputs = cpal_io::devices(false);
        let outputs = cpal_io::devices(true);
        DRIVERS.iter().find_map(|d| outputs.iter().find(|(id, name)| name.to_lowercase().contains(d) && inputs.iter().any(|(i, _)| i == id)).cloned())
    }

    pub fn create() -> Result<Self> {
        let Some((uid, name)) = Self::find() else {
            bail!("no virtual microphone: install it from 2moon (Hôte › Informations)");
        };
        let Some(device) = device_by_uid(&uid) else { bail!("audio device {name} not found") };
        let out = CpalOutput::open_device(&uid, mic::SAMPLE_RATE, 1)?;
        let previous = default_input().filter(|p| *p != device);
        set_default_input(device)?;
        info!("client microphone played into \"{name}\", set as default input");
        Ok(Self { out: Some(out), device, previous })
    }

    fn out(&mut self) -> &mut CpalOutput {
        self.out.as_mut().expect("opened in create")
    }

    pub fn write(&mut self, pcm: &[i16]) -> Result<()> {
        self.out().write(pcm)
    }

    pub fn latency_us(&mut self) -> u64 {
        self.out().latency_us()
    }

    pub fn flush(&mut self) {
        self.out().flush()
    }
}

impl Drop for VirtualMic {
    fn drop(&mut self) {
        drop(self.out.take());
        // Restore the previous default input, unless the user picked another one meanwhile.
        if let Some(prev) = self.previous {
            if default_input() == Some(self.device) {
                match set_default_input(prev) {
                    Ok(()) => info!("client microphone stopped, default input restored"),
                    Err(e) => warn!("{e:#}"),
                }
            }
        }
    }
}
