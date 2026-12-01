//! Client microphone on Windows: played into VB-CABLE ("CABLE Input"), whose
//! recording side ("CABLE Output") is made the default microphone during the
//! stream. Windows has no virtual microphone without such a driver.

use std::ffi::c_void;

use anyhow::{anyhow, bail, Result};
use moon_media::cpal_io::{self, CpalOutput};
use moon_proto::audio::mic;
use tracing::{info, warn};
use windows::core::{IUnknown, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Media::Audio::{eCapture, eCommunications, eConsole, eMultimedia, ERole, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};

/// Undocumented, but stable since Windows 7 (used by every audio switcher).
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
/// IPolicyConfig::SetDefaultEndpoint: after IUnknown (3) and ten other methods.
const SET_DEFAULT_ENDPOINT: usize = 13;

fn com_init() {
    // Already initialised on this thread is fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// The current default recording device for `role` (endpoint id).
fn default_capture(role: ERole) -> Option<String> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let dev = en.GetDefaultAudioEndpoint(eCapture, role).ok()?;
        let p = dev.GetId().ok()?;
        let id = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        id
    }
}

fn set_default_endpoint(id: &str, roles: &[ERole]) -> Result<()> {
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let unk: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
        let mut p: *mut c_void = std::ptr::null_mut();
        unk.query(&IID_POLICY_CONFIG, &mut p).ok()?;
        let vtbl = *(p as *const *const usize);
        let set: extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT = std::mem::transmute(*vtbl.add(SET_DEFAULT_ENDPOINT));
        let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
        let mut res = Ok(());
        for r in roles {
            if let Err(e) = set(p, PCWSTR(wide.as_ptr()), r.0).ok() {
                res = Err(anyhow!("cannot change the default microphone: {e}"));
            }
        }
        release(p);
        res
    }
}

/// The virtual cable; the previous default microphones are restored on drop.
pub struct VirtualMic {
    out: Option<CpalOutput>,
    capture: String,
    previous: Vec<(ERole, String)>,
}

impl VirtualMic {
    /// An installed cable: (playback endpoint id, recording endpoint id, name).
    /// VB-CABLE names them "CABLE Input (…)" and "CABLE Output (…)" (also CABLE-A, -B…).
    pub fn find() -> Option<(String, String, String)> {
        let inputs = cpal_io::devices(false);
        cpal_io::devices(true).into_iter().find_map(|(id, name)| {
            if !name.starts_with("CABLE") || !name.contains(" Input") {
                return None;
            }
            let rec = name.replacen(" Input", " Output", 1);
            let (cap, _) = inputs.iter().find(|(_, n)| *n == rec)?;
            Some((id, cap.clone(), rec))
        })
    }

    pub fn create() -> Result<Self> {
        com_init();
        let Some((play, capture, name)) = Self::find() else {
            bail!("no virtual audio cable: install VB-CABLE (2moon installer, or www.vb-cable.com)");
        };
        let out = CpalOutput::open_device(&play, mic::SAMPLE_RATE, 1)?;
        let roles = [eConsole, eMultimedia, eCommunications];
        let previous = roles.iter().filter_map(|r| Some((*r, default_capture(*r)?))).filter(|(_, id)| *id != capture).collect();
        set_default_endpoint(&capture, &roles)?;
        info!("client microphone played into VB-CABLE, \"{name}\" set as default microphone");
        Ok(Self { out: Some(out), capture, previous })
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
        // Restore the previous default microphones, unless the user picked another one meanwhile.
        for (role, prev) in &self.previous {
            if default_capture(*role).as_deref() == Some(self.capture.as_str()) {
                if let Err(e) = set_default_endpoint(prev, &[*role]) {
                    warn!("{e:#}");
                }
            }
        }
        info!("client microphone stopped, default microphone restored");
    }
}
