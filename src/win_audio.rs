//! Windows Core Audio endpoint enumeration, one-click default microphone hijacking/restoration
//! via IPolicyConfig, VB-CABLE detection/silent install, and HWND hide/show for system tray.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(crate) type RoleDefaults = [Option<String>; 3];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicRouteBackup {
    cable_id: String,
    previous: RoleDefaults,
    #[serde(default)]
    streaming: [bool; 3],
}

impl MicRouteBackup {
    pub fn previous(&self) -> &RoleDefaults {
        &self.previous
    }

    /// Only the saved restore targets should use pre-warm-up desktop IDs.
    /// The immediate apply operation must still compare against the live IDs.
    pub fn for_restore(&self, initial: &RoleDefaults, env: &AudioEnvironment) -> Self {
        let mut backup = self.clone();
        for (index, hijacked) in env.vr_roles(&self.previous).iter().enumerate() {
            if hijacked.is_some() && env.capture_devices.iter().any(|d| {
                initial[index].as_ref() == Some(&d.id)
                    && !d.is_virtual_cable && !d.is_vr_mic() && !is_hard_dummy_capture(&d.name)
            }) {
                backup.previous[index] = initial[index].clone();
            }
        }
        backup.streaming = env.vr_roles(&backup.previous).map(|id| id.is_some());
        backup
    }

    pub fn restore_targets(&self, env: &AudioEnvironment, desktop: Option<&str>) -> Self {
        let mut targets = self.clone();
        let desk = env.desktop_mic(desktop);
        for (i, saved) in self.previous.iter().enumerate() {
            let Some(id) = saved else { continue };
            let endpoint = env.capture_devices.iter().find(|d| d.id == *id);
            if self.streaming[i] || endpoint.is_some_and(AudioEndpoint::is_vr_mic) {
                if !env.steamvr_running || endpoint.is_none() {
                    if let Some(mic) = desk {
                        targets.previous[i] = Some(mic.id.clone());
                    }
                }
            }
        }
        targets
    }

    pub fn restrict_to(&mut self, confirmed: &RoleDefaults) {
        for (id, expected) in self.previous.iter_mut().zip(confirmed) {
            if id != expected {
                *id = None;
            }
        }
    }

    pub fn from_legacy(cable_id: String, original: &str) -> Self {
        Self { cable_id, previous: std::array::from_fn(|_| Some(original.into())), streaming: [false; 3] }
    }
}

fn defaults_to_restore<'a>(
    previous: &'a RoleDefaults,
    current: &RoleDefaults,
    cable_id: &str,
) -> impl Iterator<Item = (usize, &'a str)> + 'a {
    let still_using_cable = current.each_ref().map(|id| id.as_deref() == Some(cable_id));
    previous.iter().enumerate().filter_map(move |(index, original)| {
        let original = original.as_deref()?;
        still_using_cable[index].then_some((index, original))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEndpoint {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_virtual_cable: bool,
}

impl AudioEndpoint {
    pub fn is_vr_mic(&self) -> bool {
        is_vr_headset_audio(&self.name) && !is_hard_dummy_capture(&self.name)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioEnvironment {
    pub capture_devices: Vec<AudioEndpoint>,
    // eConsole, eMultimedia and eCommunications can point at different microphones.
    pub capture_defaults: RoleDefaults,
    pub render_devices: Vec<AudioEndpoint>,
    pub vbcable_render: Option<AudioEndpoint>,
    pub vbcable_capture: Option<AudioEndpoint>,
    pub vbcable_capture_disabled: bool,
    pub vbcable_driver_installed: bool,
    pub steamvr_running: bool,
}

impl AudioEnvironment {
    pub fn has_vbcable(&self) -> bool {
        self.vbcable_render.is_some() && self.vbcable_capture.is_some()
    }

    /// True when the VB-CABLE driver appears installed on Windows even though its
    /// active audio endpoints are currently disabled, unplugged, or redirected (e.g. RDP).
    pub fn vbcable_installed_but_unavailable(&self) -> bool {
        !self.has_vbcable()
            && (self.vbcable_driver_installed
                || self.vbcable_capture_disabled
                || self.vbcable_render.is_some()
                || self.vbcable_capture.is_some())
    }

    pub fn physical_mics(&self) -> Vec<&AudioEndpoint> {
        self.capture_devices
            .iter()
            .filter(|d| !d.is_virtual_cable)
            .collect()
    }

    pub fn vr_roles(&self, roles: &RoleDefaults) -> RoleDefaults {
        std::array::from_fn(|i| {
            let id = roles[i].as_ref()?;
            self.capture_devices.iter()
                .find(|d| d.id == *id && !d.is_virtual_cable && d.is_vr_mic())
                .map(|d| d.id.clone())
        })
    }

    pub fn vr_input<'a>(&'a self, roles: &RoleDefaults) -> Option<&'a AudioEndpoint> {
        // A communications-only takeover is a stronger signal than a stale
        // speaker. When conflicting clients own different roles, favor voice.
        [2, 0, 1].into_iter().find_map(|i| {
            let id = roles[i].as_ref()?;
            self.capture_devices.iter()
                .find(|d| d.id == *id && !d.is_virtual_cable && d.is_vr_mic())
        })
    }

    pub fn desktop_mic(&self, remembered: Option<&str>) -> Option<&AudioEndpoint> {
        let physical = || self.capture_devices.iter().filter(|d| {
            !d.is_virtual_cable && !d.is_vr_mic() && !is_hard_dummy_capture(&d.name)
        });
        physical().find(|d| Some(d.id.as_str()) == remembered)
            .or_else(|| physical().find(|d| d.is_default))
            .or_else(|| {
                let token = device_hardware_token(&self.default_physical_speaker()?.name)?;
                physical().find(|d| device_hardware_token(&d.name).as_deref() == Some(&token))
            })
            .or_else(|| physical().next())
    }

    pub fn default_physical_mic(&self) -> Option<&AudioEndpoint> {
        self.auto_mic(None, None)
    }

    /// The default capture endpoint is usually our own cable while streaming.
    /// Use the active headset as evidence, never the order of installed VR drivers.
    pub fn auto_mic(&self, desktop: Option<&str>, active: Option<&str>) -> Option<&AudioEndpoint> {
        let usable = || self.capture_devices.iter().filter(|d| {
            !d.is_virtual_cable && !is_hard_dummy_capture(&d.name)
        });
        let current = usable().find(|d| Some(d.id.as_str()) == active);
        let default = usable().find(|d| d.is_default);
        if self.steamvr_running {
            if let Some(mic) = self.vr_input(&self.capture_defaults)
                .or_else(|| default.filter(|d| d.is_vr_mic()))
            {
                return Some(mic);
            }
            let vendor = self.render_devices.iter()
                .find(|d| d.is_default && !d.is_virtual_cable && !is_hard_dummy_render(&d.name))
                .and_then(|d| vr_vendor_tag(&d.name));
            if let Some(tag) = vendor {
                if let Some(mic) = usable().find(|d| vr_vendor_tag(&d.name) == Some(tag)) {
                    return Some(mic);
                }
            }
            if let Some(mic) = default.or(current) {
                return Some(mic);
            }
        }

        let desk = || usable().filter(|d| !d.is_vr_mic());
        let remembered = desk().find(|d| Some(d.id.as_str()) == desktop);
        // Some streaming drivers leave their virtual endpoint marked default after exit.
        if active.is_some() && current.is_none_or(AudioEndpoint::is_vr_mic) && remembered.is_some() {
            return remembered;
        }
        default.filter(|d| !d.is_vr_mic())
            .or_else(|| self.desktop_mic(desktop))
            .or(current)
            .or(default)
            .or_else(|| usable().next())
    }

    pub fn select_mic(&self, manual: Option<&str>, desktop: Option<&str>, active: Option<&str>) -> Option<&AudioEndpoint> {
        match manual {
            Some(key) => {
                let devices = || self.capture_devices.iter().filter(|d| !d.is_virtual_cable);
                if let Some(mic) = devices().find(|d| d.id == key) {
                    return Some(mic);
                }
                // Older preferences stored friendly names, not endpoint IDs.
                // Reject duplicate names rather than silently opening the wrong mic.
                if key.starts_with("{0.") {
                    return None;
                }
                let mut matches = devices().filter(|d| d.name == key);
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            }
            None => self.auto_mic(desktop, active),
        }
    }

    pub fn default_physical_speaker(&self) -> Option<&AudioEndpoint> {
        if self.steamvr_running {
            return self
                .render_devices
                .iter()
                .find(|d| d.is_default && !d.is_virtual_cable && !is_hard_dummy_render(&d.name))
                .or_else(|| {
                    self.render_devices.iter().find(|d| {
                        !d.is_virtual_cable
                            && !is_hard_dummy_render(&d.name)
                            && is_vr_headset_audio(&d.name)
                    })
                })
                .or_else(|| {
                    self.render_devices
                        .iter()
                        .find(|d| !d.is_virtual_cable && !is_hard_dummy_render(&d.name))
                })
                .or_else(|| self.render_devices.iter().find(|d| !d.is_virtual_cable));
        }

        self.render_devices
            .iter()
            .find(|d| {
                d.is_default
                    && !d.is_virtual_cable
                    && !is_hard_dummy_render(&d.name)
                    && !is_vr_headset_audio(&d.name)
            })
            .or_else(|| {
                self.render_devices.iter().find(|d| {
                    !d.is_virtual_cable
                        && !is_hard_dummy_render(&d.name)
                        && !is_vr_headset_audio(&d.name)
                })
            })
            .or_else(|| {
                self.render_devices
                    .iter()
                    .find(|d| d.is_default && !d.is_virtual_cable)
            })
            .or_else(|| self.render_devices.iter().find(|d| !d.is_virtual_cable))
    }
}

/// Loopback or remote-desktop dummy capture endpoints that should never be auto-selected.
fn is_hard_dummy_capture(name: &str) -> bool {
    let low = name.to_lowercase();
    is_hard_dummy_render(name)
        || low.contains("streaming speaker")
        || low.contains("streamingspeaker")
        || low.contains("stereo mix")
        || low.contains("立体声混音")
        || low.contains("(mic device)")
}

/// Remote-desktop or virtual mixer endpoints that are not real local speakers/headphones.
fn is_hard_dummy_render(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("uu远程")
        || low.contains("todesk")
        || low.contains("sunlogin")
        || low.contains("parsec")
        || low.contains("voicemeeter")
}

/// VR headset streaming audio devices (deprioritized on desktop, trusted/prioritized when SteamVR runs).
fn is_vr_headset_audio(name: &str) -> bool {
    vr_vendor_tag(name).is_some()
}

fn vr_vendor_tag(name: &str) -> Option<&'static str> {
    let low = name.to_lowercase();
    if low.contains("pico") {
        Some("pico")
    } else if low.contains("virtual desktop") || low.contains("vdvad") {
        Some("vd")
    } else if low.contains("oculus") || low.contains("quest") {
        Some("oculus")
    } else if low.contains("alvr") {
        Some("alvr")
    } else if low.contains("steam streaming") || low.contains("valve index") || low.contains("vive") {
        Some("steam")
    } else {
        None
    }
}

/// Extract the parenthesized hardware name (e.g. `"耳机 (HyperX Cloud III)"` -> `"hyperx cloud iii"`).
fn device_hardware_token(name: &str) -> Option<String> {
    let start = name.rfind('(')?;
    let end = name[start + 1..].find(')')?;
    let token = name[start + 1..start + 1 + end].trim().to_lowercase();
    (!token.is_empty()).then_some(token)
}

fn is_vbcable_name(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("vb-audio virtual cable")
        || low.contains("cable input")
        || low.contains("cable output")
        || low.contains("cable in 16ch")
        || low.contains("easy-rvc")
}

fn is_vbcable_16ch(name: &str) -> bool {
    let low = name.to_lowercase();
    low.contains("16ch") && (low.contains("cable") || low.contains("vb-audio"))
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Devices::FunctionDiscovery::{
        PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
    };
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED,
        DEVICE_STATE_UNPLUGGED,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
        STGM_READ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, SendMessageW, SetForegroundWindow, ShowWindow, ICON_BIG,
        ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON,
        SM_CYSMICON, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_SETICON,
    };
    use windows_core::{interface, GUID, HRESULT, PCWSTR, PWSTR};

    // Standard Windows Vista+ undocumented IPolicyConfig interface for setting default audio device
    const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

    struct ComApartment(bool);

    impl ComApartment {
        fn enter() -> Self {
            Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() })
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    unsafe trait IPolicyConfig: windows_core::IUnknown {
        fn get_mix_format(&self, device_name: PCWSTR, format: *mut *mut core::ffi::c_void) -> HRESULT;
        fn get_device_format(&self, device_name: PCWSTR, default: i32, format: *mut *mut core::ffi::c_void) -> HRESULT;
        fn reset_device_format(&self, device_name: PCWSTR) -> HRESULT;
        fn set_device_format(&self, device_name: PCWSTR, endpoint_fmt: *mut core::ffi::c_void, mix_fmt: *mut core::ffi::c_void) -> HRESULT;
        fn get_processing_period(&self, device_name: PCWSTR, default: i32, default_period: *mut i64, min_period: *mut i64) -> HRESULT;
        fn set_processing_period(&self, device_name: PCWSTR, period: *mut i64) -> HRESULT;
        fn get_share_mode(&self, device_name: PCWSTR, mode: *mut core::ffi::c_void) -> HRESULT;
        fn set_share_mode(&self, device_name: PCWSTR, mode: *mut core::ffi::c_void) -> HRESULT;
        fn get_property_value(
            &self,
            device_name: PCWSTR,
            b_fx_store: i32,
            key: *const windows::Win32::Foundation::PROPERTYKEY,
            value: *mut PROPVARIANT,
        ) -> HRESULT;
        fn set_property_value(
            &self,
            device_name: PCWSTR,
            b_fx_store: i32,
            key: *const windows::Win32::Foundation::PROPERTYKEY,
            value: *mut PROPVARIANT,
        ) -> HRESULT;
        fn set_default_endpoint(&self, device_name: PCWSTR, role: ERole) -> HRESULT;
        fn set_endpoint_visibility(&self, device_name: PCWSTR, visible: i32) -> HRESULT;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    unsafe fn device_id(dev: &IMMDevice) -> Option<String> {
        let pwstr: PWSTR = dev.GetId().ok()?;
        let id = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
        id
    }

    unsafe fn device_friendly_name(dev: &IMMDevice) -> Option<String> {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        if let Ok(prop) = store.GetValue(&PKEY_Device_FriendlyName) {
            let text = prop.to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
        if let Ok(prop) = store.GetValue(&PKEY_DeviceInterface_FriendlyName) {
            let text = prop.to_string();
            if !text.is_empty() {
                return Some(text);
            }
        }
        None
    }

    unsafe fn enum_flow_with_mask(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        state_mask: u32,
    ) -> Vec<AudioEndpoint> {
        let default_id = enumerator
            .GetDefaultAudioEndpoint(flow, eConsole)
            .ok()
            .and_then(|d| device_id(&d));

        let Ok(collection) = enumerator.EnumAudioEndpoints(flow, windows::Win32::Media::Audio::DEVICE_STATE(state_mask)) else {
            return Vec::new();
        };
        let count = collection.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);

        for i in 0..count {
            if let Ok(dev) = collection.Item(i) {
                if let (Some(id), Some(name)) = (device_id(&dev), device_friendly_name(&dev)) {
                    let is_default = default_id.as_deref() == Some(id.as_str());
                    let is_virtual_cable = is_vbcable_name(&name);
                    out.push(AudioEndpoint {
                        id,
                        name,
                        is_default,
                        is_virtual_cable,
                    });
                }
            }
        }
        out
    }

    fn detect_vbcable_driver_installed() -> bool {
        if std::path::Path::new(r"C:\Windows\System32\drivers\vbaudio_cable64_win7.sys").is_file()
            || std::path::Path::new(r"C:\Windows\System32\drivers\vbaudio_cable64_win10.sys").is_file()
        {
            return true;
        }
        unsafe {
            use windows::Win32::System::Registry::{
                HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
            };
            let subkey = to_wide(r"SYSTEM\CurrentControlSet\Services\VBAudioVACWDM");
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
            {
                let _ = RegCloseKey(hkey);
                return true;
            }
        }
        false
    }

    fn detect_steamvr_running() -> bool {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };

        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return false;
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = false;
            if Process32FirstW(snapshot, &mut entry).is_ok() {
                loop {
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    if exe.eq_ignore_ascii_case("vrserver.exe")
                        || exe.eq_ignore_ascii_case("vrmonitor.exe")
                    {
                        found = true;
                        break;
                    }
                    if Process32NextW(snapshot, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snapshot);
            found
        }
    }

    pub fn inspect_audio_environment() -> AudioEnvironment {
        let driver_installed = detect_vbcable_driver_installed();
        let steamvr_running = detect_steamvr_running();
        unsafe {
            let _com = ComApartment::enter();
            let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return AudioEnvironment {
                    vbcable_driver_installed: driver_installed,
                    steamvr_running,
                    ..AudioEnvironment::default()
                };
            };

            let capture_devices = enum_flow_with_mask(&enumerator, eCapture, DEVICE_STATE_ACTIVE.0);
            let render_devices = enum_flow_with_mask(&enumerator, eRender, DEVICE_STATE_ACTIVE.0);
            // Include disabled & unplugged render endpoints when locating VB-CABLE internal channel,
            // because it is auto-hidden while voice changer is idle.
            let all_render = enum_flow_with_mask(
                &enumerator,
                eRender,
                DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0 | DEVICE_STATE_UNPLUGGED.0,
            );

            let vbcable_render = all_render
                .iter()
                .find(|d| {
                    let low = d.name.to_lowercase();
                    !is_vbcable_16ch(&d.name)
                        && (low.contains("cable input") || low.contains("easy-rvc"))
                })
                .or_else(|| {
                    all_render
                        .iter()
                        .find(|d| d.is_virtual_cable && !is_vbcable_16ch(&d.name))
                })
                .cloned();
            let vbcable_capture = capture_devices
                .iter()
                .find(|d| {
                    let low = d.name.to_lowercase();
                    !is_vbcable_16ch(&d.name)
                        && (low.contains("cable output") || low.contains("easy-rvc"))
                })
                .or_else(|| {
                    capture_devices
                        .iter()
                        .find(|d| d.is_virtual_cable && !is_vbcable_16ch(&d.name))
                })
                .cloned();
            let vbcable_capture_disabled = if vbcable_capture.is_some() {
                false
            } else {
                let inactive_capture = enum_flow_with_mask(
                    &enumerator,
                    eCapture,
                    DEVICE_STATE_DISABLED.0 | DEVICE_STATE_UNPLUGGED.0,
                );
                inactive_capture.iter().any(|d| {
                    let low = d.name.to_lowercase();
                    !is_vbcable_16ch(&d.name)
                        && (d.is_virtual_cable
                            || low.contains("cable output")
                            || low.contains("easy-rvc"))
                })
            };

            AudioEnvironment {
                capture_defaults: role_defaults(&enumerator, eCapture).unwrap_or_default(),
                capture_devices,
                render_devices,
                vbcable_render,
                vbcable_capture,
                vbcable_capture_disabled,
                vbcable_driver_installed: driver_installed,
                steamvr_running,
            }
        }
    }

    /// Dynamically shows (enables) or hides (disables) the VB-CABLE internal render channel
    /// (`Easy-RVC 内部通道-勿选`), while protecting the user's real speakers/headphones from being displaced.
    pub fn set_vbcable_render_visible(visible: bool) -> Result<(), String> {
        let env = inspect_audio_environment();
        let Some(vb_render) = env.vbcable_render.clone() else {
            return Ok(());
        };
        unsafe {
            let _com = ComApartment::enter();
            let (enumerator, policy) = audio_interfaces()?;
            let previous = role_defaults(&enumerator, eRender)?;
            if !visible && previous.iter().any(|id| id.as_deref() == Some(vb_render.id.as_str())) {
                return Ok(());
            }

            let wide = to_wide(&vb_render.id);
            let hr = policy.set_endpoint_visibility(PCWSTR(wide.as_ptr()), if visible { 1 } else { 0 });
            if hr.is_err() {
                return Err(format!("切换内部通道显隐失败 ({:?})", hr));
            }
            if visible {
                // Poll GetDevice().GetState() until Audiosrv publishes the newly enabled endpoint
                // (up to 400ms), then always restore default render roles to protect user speakers.
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
                let mut became_active = false;
                loop {
                    let state = enumerator
                        .GetDevice(PCWSTR(wide.as_ptr()))
                        .and_then(|d| d.GetState())
                        .map(|s| s.0);
                    if state == Ok(DEVICE_STATE_ACTIVE.0) {
                        became_active = true;
                        std::thread::sleep(std::time::Duration::from_millis(30));
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                let restore_result = role_defaults(&enumerator, eRender)
                    .and_then(|current| restore_roles(&policy, &previous, &current, &vb_render.id));
                if !became_active {
                    let rollback_hr = policy.set_endpoint_visibility(PCWSTR(wide.as_ptr()), 0);
                    let timeout_err = "虚拟声卡内部通道启用超时，请检查 Windows 声音设置后重试。";
                    let mut message = timeout_err.to_owned();
                    if let Err(restore_err) = restore_result {
                        message.push(' ');
                        message.push_str(&restore_err);
                    }
                    if rollback_hr.is_err() {
                        message.push_str(&format!("（回滚隐藏失败: {:?}）", rollback_hr));
                    }
                    return Err(message);
                }
                restore_result?;
            }
            Ok(())
        }
    }

    unsafe fn audio_interfaces() -> Result<(IMMDeviceEnumerator, IPolicyConfig), String> {
        let enumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("无法枚举 Windows 音频设备：{e}"))?;
        let policy = CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
            .map_err(|e| format!("无法初始化 Windows 音频切换接口：{e}"))?;
        Ok((enumerator, policy))
    }

    unsafe fn role_defaults(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
    ) -> Result<RoleDefaults, String> {
        let mut defaults: RoleDefaults = Default::default();
        for (index, role) in ROLES.into_iter().enumerate() {
            match enumerator.GetDefaultAudioEndpoint(flow, role) {
                Ok(endpoint) => {
                    defaults[index] = Some(device_id(&endpoint).ok_or("无法读取默认音频设备 ID")?);
                }
                // HRESULT_FROM_WIN32(ERROR_NOT_FOUND): no default for this role.
                Err(error) if error.code() == HRESULT(0x80070490u32 as i32) => {}
                Err(error) => return Err(format!("无法读取 Windows 默认音频设备：{error}")),
            }
        }
        Ok(defaults)
    }

    unsafe fn set_role(policy: &IPolicyConfig, index: usize, device_id: &str) -> Result<(), String> {
        let wide = to_wide(device_id);
        policy.set_default_endpoint(PCWSTR(wide.as_ptr()), ROLES[index])
            .ok().map_err(|error| format!("切换系统默认音频设备失败：{error}"))
    }

    unsafe fn restore_roles(
        policy: &IPolicyConfig,
        previous: &RoleDefaults,
        current: &RoleDefaults,
        cable_id: &str,
    ) -> Result<(), String> {
        let mut result = Ok(());
        for (index, original) in defaults_to_restore(previous, current, cable_id) {
            if original != cable_id {
                if let Err(error) = set_role(policy, index, original) {
                    result = Err(error);
                }
            }
        }
        result
    }

    pub fn capture_recording_route(cable_id: String) -> Result<MicRouteBackup, String> {
        unsafe {
            let _com = ComApartment::enter();
            let (enumerator, _) = audio_interfaces()?;
            let previous = role_defaults(&enumerator, eCapture)?;
            Ok(MicRouteBackup { cable_id, previous, streaming: [false; 3] })
        }
    }

    pub fn apply_recording_route(backup: &MicRouteBackup) -> Result<(), String> {
        unsafe {
            let _com = ComApartment::enter();
            let (enumerator, policy) = audio_interfaces()?;
            let current = role_defaults(&enumerator, eCapture)?;
            for (index, original) in backup.previous.iter().enumerate() {
                if original.is_some() && current[index] == *original
                    && original.as_deref() != Some(backup.cable_id.as_str())
                {
                    set_role(&policy, index, &backup.cable_id)?;
                }
            }
            Ok(())
        }
    }

    pub fn restore_recording_route(backup: &MicRouteBackup) -> Result<(), String> {
        unsafe {
            let _com = ComApartment::enter();
            let (enumerator, policy) = audio_interfaces()?;
            let current = role_defaults(&enumerator, eCapture)?;
            restore_roles(&policy, &backup.previous, &current, &backup.cable_id)
        }
    }

    pub fn hide_window(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let _ = ShowWindow(HWND(hwnd_raw as *mut core::ffi::c_void), SW_HIDE);
        }
    }

    pub fn show_window(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    pub fn apply_window_icon(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let Ok(hmodule) = GetModuleHandleW(None) else {
                return;
            };
            let hinstance = HINSTANCE(hmodule.0);
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let icon_res = PCWSTR(1usize as *const u16);

            let big_w = GetSystemMetrics(SM_CXICON).max(32);
            let big_h = GetSystemMetrics(SM_CYICON).max(32);
            if let Ok(handle) = LoadImageW(
                Some(hinstance),
                icon_res,
                IMAGE_ICON,
                big_w,
                big_h,
                LR_DEFAULTCOLOR | LR_SHARED,
            ) {
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(handle.0 as isize)));
            }

            let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
            let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);
            if let Ok(handle) = LoadImageW(
                Some(hinstance),
                icon_res,
                IMAGE_ICON,
                sm_w,
                sm_h,
                LR_DEFAULTCOLOR | LR_SHARED,
            ) {
                let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(handle.0 as isize)));
            }
        }
    }

    /// Downloads the complete vendor package and waits for its interactive installer.
    pub fn launch_vbcable_installer() -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| err.to_string())?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "EasyRVC-VBCABLE-{}-{timestamp}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).map_err(|err| err.to_string())?;
        let script = r#"
            $ErrorActionPreference = 'Stop'
            [Console]::OutputEncoding = [Text.Encoding]::UTF8
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            $zip = Join-Path $env:EASY_RVC_DRIVER_DIR 'vbcable.zip'
            Invoke-WebRequest -Uri 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip' -OutFile $zip -UseBasicParsing -TimeoutSec 120
            Expand-Archive -LiteralPath $zip -DestinationPath $env:EASY_RVC_DRIVER_DIR
            $setup = Get-ChildItem -LiteralPath $env:EASY_RVC_DRIVER_DIR -Recurse -File -Filter 'VBCABLE_Setup_x64.exe' | Select-Object -First 1
            if (!$setup) { throw 'The VB-CABLE package does not contain the installer' }
            foreach ($name in @('vbMmeCable64_win10.inf', 'vbaudio_cable64_win10.cat', 'vbaudio_cable64_win10.sys')) {
                if (!(Test-Path -LiteralPath (Join-Path $setup.DirectoryName $name) -PathType Leaf)) {
                    throw "The VB-CABLE package is missing $name"
                }
            }
            $signature = Get-AuthenticodeSignature -LiteralPath $setup.FullName
            if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'BUREL VINCENT') {
                throw 'The VB-CABLE installer signature could not be verified'
            }
            $installer = Start-Process -FilePath $setup.FullName -WorkingDirectory $setup.DirectoryName -Verb RunAs -Wait -PassThru
            if ($installer.ExitCode -notin @(0, 1641, 3010)) {
                throw "VB-CABLE setup exited with code $($installer.ExitCode)"
            }
        "#;
        let result = std::process::Command::new("powershell.exe")
            .creation_flags(0x0800_0000)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("EASY_RVC_DRIVER_DIR", &dir)
            .output();
        let _ = std::fs::remove_dir_all(&dir);
        let output = result.map_err(|err| err.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }

    fn run_elevated(exe: &PathBuf, args: &str) -> Result<(), String> {
        let verb = to_wide("runas");
        let file = to_wide(&exe.to_string_lossy());
        let params = to_wide(args);
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(params.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err("调起管理员权限安装被取消或失败。".into());
        }
        Ok(())
    }

    fn shell_open_detached(target: String, ensure_dir: bool) {
        std::thread::spawn(move || {
            if ensure_dir {
                let _ = std::fs::create_dir_all(&target);
            }
            unsafe {
                let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let verb = to_wide("open");
                let wide_target = to_wide(&target);
                ShellExecuteW(
                    None,
                    PCWSTR(verb.as_ptr()),
                    PCWSTR(wide_target.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
                if com_hr.is_ok() {
                    CoUninitialize();
                }
            }
        });
    }

    pub fn open_url(url: &str) -> Result<(), String> {
        let trimmed = url.trim();
        if trimmed.is_empty()
            || !(trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        {
            return Err("无效的外部链接地址".into());
        }
        shell_open_detached(trimmed.to_string(), false);
        Ok(())
    }

    #[repr(C)]
    struct RawPropVariantLpwstr {
        vt: u16, // VT_LPWSTR = 31
        r1: u16,
        r2: u16,
        r3: u16,
        pwsz_val: *mut u16,
        _pad: usize,
    }

    unsafe fn set_device_desc_lpwstr(
        policy: &IPolicyConfig,
        pcw: PCWSTR,
        new_name: &str,
    ) -> HRESULT {
        let mut wide = to_wide(new_name);
        let mut raw = RawPropVariantLpwstr {
            vt: 31, // VT_LPWSTR
            r1: 0,
            r2: 0,
            r3: 0,
            pwsz_val: wide.as_mut_ptr(),
            _pad: 0,
        };
        policy.set_property_value(
            pcw,
            0,
            &PKEY_Device_DeviceDesc,
            (&mut raw as *mut RawPropVariantLpwstr).cast::<PROPVARIANT>(),
        )
    }

    /// Hides confusing `CABLE In 16ch` and renames `CABLE Input` / `CABLE Output` via
    /// `IPolicyConfig::SetPropertyValue` (delegates directly to Windows Audio Service `Audiosrv`).
    pub fn apply_vbcable_friendly_names() -> Result<(usize, usize), (bool, String)> {
        unsafe {
            let _com = ComApartment::enter();
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| (false, format!("无法初始化音频枚举器: {e}")))?;
            let policy: IPolicyConfig =
                CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
                    .map_err(|e| (false, format!("无法初始化 IPolicyConfig: {e}")))?;

            let mut hidden_count = 0usize;
            let mut renamed_count = 0usize;
            let mut need_admin = false;
            let mut last_err: Option<String> = None;

            // Process Render endpoints (include disabled so hidden CABLE Input is also renamed while idle)
            let render_mask =
                windows::Win32::Media::Audio::DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0);
            if let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, render_mask) {
                let count = collection.GetCount().unwrap_or(0);
                for i in 0..count {
                    if let Ok(dev) = collection.Item(i) {
                        let (Some(id), Some(name)) = (device_id(&dev), device_friendly_name(&dev))
                        else {
                            continue;
                        };
                        let wide = to_wide(&id);
                        let pcw = PCWSTR(wide.as_ptr());

                        if is_vbcable_16ch(&name) {
                            if dev.GetState().ok() == Some(DEVICE_STATE_ACTIVE) {
                                let hr = policy.set_endpoint_visibility(pcw, 0);
                                if hr.is_ok() {
                                    hidden_count += 1;
                                } else if hr.0 == 0x80070005u32 as i32 {
                                    need_admin = true;
                                } else {
                                    last_err = Some(format!("隐藏 16ch 失败 ({:?})", hr));
                                }
                            }
                        } else if is_vbcable_name(&name) {
                            let hr = set_device_desc_lpwstr(&policy, pcw, "Easy-RVC 内部通道-勿选");
                            if hr.is_ok() {
                                renamed_count += 1;
                            } else if hr.0 == 0x80070005u32 as i32 {
                                need_admin = true;
                            } else {
                                last_err = Some(format!("重命名 CABLE Input 失败 ({:?})", hr));
                            }
                        }
                    }
                }
            }

            // Process Capture endpoints (rename CABLE Output -> Easy-RVC 虚拟麦克风)
            if let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) {
                let count = collection.GetCount().unwrap_or(0);
                for i in 0..count {
                    if let Ok(dev) = collection.Item(i) {
                        let (Some(id), Some(name)) = (device_id(&dev), device_friendly_name(&dev))
                        else {
                            continue;
                        };
                        let wide = to_wide(&id);
                        let pcw = PCWSTR(wide.as_ptr());

                        if is_vbcable_16ch(&name) {
                            let hr = policy.set_endpoint_visibility(pcw, 0);
                            if hr.is_ok() {
                                hidden_count += 1;
                            } else if hr.0 == 0x80070005u32 as i32 {
                                need_admin = true;
                            }
                        } else if is_vbcable_name(&name) {
                            let hr = set_device_desc_lpwstr(&policy, pcw, "Easy-RVC 虚拟麦克风");
                            if hr.is_ok() {
                                renamed_count += 1;
                            } else if hr.0 == 0x80070005u32 as i32 {
                                need_admin = true;
                            } else {
                                last_err = Some(format!("重命名 CABLE Output 失败 ({:?})", hr));
                            }
                        }
                    }
                }
            }

            if need_admin {
                return Err((true, "需要管理员权限修改系统音频设备属性".into()));
            }
            if renamed_count == 0 && hidden_count == 0 {
                if let Some(err) = last_err {
                    return Err((false, err));
                }
            }
            Ok((renamed_count, hidden_count))
        }
    }

    pub fn apply_vbcable_friendly_names_elevated() -> Result<(), String> {
        apply_vbcable_friendly_names()
            .map(|_| ())
            .map_err(|(_, msg)| msg)
    }

    /// Tries in-process via Audiosrv first (zero UAC if allowed); falls back to elevated helper if E_ACCESSDENIED.
    pub fn launch_vbcable_organizer() -> Result<String, String> {
        match apply_vbcable_friendly_names() {
            Ok((renamed, hidden)) => Ok(format!(
                "整理完成：已重命名 {} 个虚拟设备，隐藏 {} 个多余 16ch 设备！",
                renamed, hidden
            )),
            Err((true, _)) => {
                let exe = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {e}"))?;
                run_elevated(&exe, "--optimize-vbcable")?;
                Ok("已通过管理员权限整理虚拟声卡（隐藏 16ch 并改名为 Easy-RVC 虚拟麦克风），稍等 1 秒点「刷新」即可。".into())
            }
            Err((false, msg)) => Err(msg),
        }
    }

    pub fn open_folder(path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        shell_open_detached(trimmed.to_string(), true);
    }
}

#[cfg(windows)]
pub use win_impl::{
    apply_recording_route, apply_vbcable_friendly_names_elevated, apply_window_icon,
    capture_recording_route, hide_window, inspect_audio_environment, launch_vbcable_installer,
    launch_vbcable_organizer, open_folder, open_url, restore_recording_route,
    set_vbcable_render_visible, show_window,
};

#[cfg(not(windows))]
pub fn apply_vbcable_friendly_names_elevated() -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn launch_vbcable_organizer() -> Result<String, String> {
    Err("仅支持 Windows".into())
}
#[cfg(not(windows))]
pub fn set_vbcable_render_visible(_visible: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn inspect_audio_environment() -> AudioEnvironment {
    AudioEnvironment::default()
}
#[cfg(not(windows))]
pub fn capture_recording_route(_cable_id: String) -> Result<MicRouteBackup, String> {
    Err("仅支持 Windows".into())
}
#[cfg(not(windows))]
pub fn apply_recording_route(_backup: &MicRouteBackup) -> Result<(), String> { Ok(()) }
#[cfg(not(windows))]
pub fn restore_recording_route(_backup: &MicRouteBackup) -> Result<(), String> { Ok(()) }
#[cfg(not(windows))]
pub fn hide_window(_hwnd_raw: isize) {}
#[cfg(not(windows))]
pub fn show_window(_hwnd_raw: isize) {}
#[cfg(not(windows))]
pub fn apply_window_icon(_hwnd_raw: isize) {}
#[cfg(not(windows))]
pub fn open_folder(_path: &str) {}
#[cfg(not(windows))]
pub fn launch_vbcable_installer() -> Result<(), String> {
    Err("VB-CABLE 仅支持 Windows".into())
}
#[cfg(not(windows))]
pub fn open_url(_url: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmup_takeover_saves_desktop_and_reclaim_does_not_touch_changed_roles() {
        let desktop = AudioEndpoint {
            id: "desk".into(), name: "USB Mic".into(), is_default: false, is_virtual_cable: false,
        };
        let vr = AudioEndpoint { id: "vd".into(), name: "Virtual Desktop Audio".into(), ..desktop.clone() };
        let mut env = AudioEnvironment { capture_devices: vec![desktop, vr], ..Default::default() };
        let mut route = MicRouteBackup {
            streaming: [false; 3],
            cable_id: "cable".into(),
            previous: [Some("custom".into()), Some("vd".into()), Some("vd".into())],
        };
        let initial = [Some("desk".into()), Some("removed".into()), Some("desk".into())];
        let backup = route.for_restore(&initial, &env);
        assert_eq!(backup.previous, [Some("custom".into()), Some("vd".into()), Some("desk".into())]);
        assert_eq!(route.previous[2].as_deref(), Some("vd"));
        route.restrict_to(&[None, Some("pico".into()), Some("vd".into())]);
        assert_eq!(route.previous, [None, None, Some("vd".into())]);
        env.capture_devices.pop();
        env.capture_devices.push(AudioEndpoint {
            id: "other".into(), name: "Other default".into(), is_default: true, is_virtual_cable: false,
        });
        assert_eq!(env.auto_mic(Some("desk"), Some("vd")).unwrap().id, "desk");
    }

    #[test]
    fn vr_first_and_crash_recovery_only_retarget_owned_streaming_roles() {
        let endpoint = |id: &str, name: &str| AudioEndpoint {
            id: id.into(), name: name.into(), is_default: false, is_virtual_cable: false,
        };
        for name in ["PicoStreamingMicrophone", "Virtual Desktop Audio", "Oculus", "ALVR", "Steam Streaming"] {
            let mut env = AudioEnvironment {
                steamvr_running: true,
                capture_devices: vec![endpoint("other", "Webcam"), endpoint("desk", "HyperX Cloud III"),
                                      endpoint("vr", name)],
                ..Default::default()
            };
            let initial = [Some("vr".into()), Some("other".into()), Some("vr".into())];
            let route = MicRouteBackup {
                cable_id: "cable".into(), previous: initial.clone(), streaming: [false; 3],
            }.for_restore(&initial, &env);
            assert_eq!(route.restore_targets(&env, Some("desk")).previous, initial);
            let record = serde_json::to_string(&route).unwrap();
            let recovered: MicRouteBackup = serde_json::from_str(&record).unwrap();
            env.steamvr_running = false;
            for _ in 0..2 {
                let targets = recovered.restore_targets(&env, Some("desk"));
                assert_eq!(targets.previous, [Some("desk".into()), Some("other".into()), Some("desk".into())]);
                let current = [Some("cable".into()), Some("cable".into()), Some("user-change".into())];
                assert_eq!(defaults_to_restore(&targets.previous, &current, "cable").collect::<Vec<_>>(),
                           [(0, "desk"), (1, "other")]);
                env.capture_devices.retain(|d| d.id != "vr");
            }
        }
    }

    #[test]
    fn restoration_keeps_roles_the_user_changed() {
        let previous = [Some("desktop".into()), Some("media".into()), Some("headset".into())];
        let current = [Some("cable".into()), Some("external-speaker".into()), Some("cable".into())];
        let restored: Vec<_> = defaults_to_restore(&previous, &current, "cable").collect();
        assert_eq!(restored, [(0, "desktop"), (2, "headset")]);
    }

    #[test]
    fn distinguishes_driver_installed_but_unavailable_from_missing() {
        let mut env = AudioEnvironment::default();
        assert!(!env.has_vbcable());
        assert!(!env.vbcable_installed_but_unavailable());

        env.vbcable_driver_installed = true;
        assert!(!env.has_vbcable());
        assert!(env.vbcable_installed_but_unavailable());
    }

    #[test]
    fn skips_vr_streaming_virtual_mics_and_prefers_matching_headset_mic() {
        let env = AudioEnvironment {
            capture_devices: vec![
                AudioEndpoint {
                    id: "cable".into(),
                    name: "Easy-RVC 虚拟麦克风 (VB-Audio Virtual Cable)".into(),
                    is_default: true,
                    is_virtual_cable: true,
                },
                AudioEndpoint {
                    id: "pico".into(),
                    name: "麦克风阵列 (Pico Streaming Speaker)".into(),
                    is_default: false,
                    is_virtual_cable: false,
                },
                AudioEndpoint {
                    id: "realtek".into(),
                    name: "麦克风 (Realtek High Definition Audio)".into(),
                    is_default: false,
                    is_virtual_cable: false,
                },
                AudioEndpoint {
                    id: "hyperx".into(),
                    name: "麦克风 (HyperX Cloud III)".into(),
                    is_default: false,
                    is_virtual_cable: false,
                },
            ],
            render_devices: vec![AudioEndpoint {
                id: "spk".into(),
                name: "耳机 (HyperX Cloud III)".into(),
                is_default: true,
                is_virtual_cable: false,
            }],
            ..Default::default()
        };

        let picked = env.default_physical_mic().expect("should pick headset mic");
        assert_eq!(picked.id, "hyperx");
    }

    #[test]
    fn steamvr_active_trusts_active_vr_default_and_matches_pico_or_vd() {
        let base_captures = vec![
            AudioEndpoint {
                id: "vd".into(),
                name: "麦克风 (Virtual Desktop Audio)".into(),
                is_default: true,
                is_virtual_cable: false,
            },
            AudioEndpoint {
                id: "pico_spk_arr".into(),
                name: "麦克风阵列 (Pico Streaming Speaker)".into(),
                is_default: false,
                is_virtual_cable: false,
            },
            AudioEndpoint {
                id: "hyperx".into(),
                name: "麦克风 (HyperX Cloud III)".into(),
                is_default: false,
                is_virtual_cable: false,
            },
            AudioEndpoint {
                id: "pico_mic".into(),
                name: "麦克风 (PicoStreamingMicrophone)".into(),
                is_default: false,
                is_virtual_cable: false,
            },
        ];

        // 1. Desktop (SteamVR off): even if VD was left as stale default, pick desktop HyperX mic.
        let desktop_env = AudioEnvironment {
            capture_devices: base_captures.clone(),
            render_devices: vec![AudioEndpoint {
                id: "hyperx_spk".into(),
                name: "耳机 (HyperX Cloud III)".into(),
                is_default: true,
                is_virtual_cable: false,
            }],
            steamvr_running: false,
            ..Default::default()
        };
        assert_eq!(desktop_env.default_physical_mic().unwrap().id, "hyperx");

        // 2. SteamVR + Quest (VD sets default mic to Virtual Desktop Audio): trust VD mic.
        let quest_env = AudioEnvironment {
            capture_devices: base_captures.clone(),
            render_devices: vec![AudioEndpoint {
                id: "vd_spk".into(),
                name: "扬声器 (Virtual Desktop Audio)".into(),
                is_default: true,
                is_virtual_cable: false,
            }],
            steamvr_running: true,
            ..Default::default()
        };
        assert_eq!(quest_env.default_physical_mic().unwrap().id, "vd");
        assert_eq!(quest_env.default_physical_speaker().unwrap().id, "vd_spk");

        // 3. SteamVR + Pico (default mic temporarily hijacked by Easy-RVC, default speaker is Pico):
        //    match PicoStreamingMicrophone (never Pico Streaming Speaker loopback!).
        let mut pico_captures = base_captures;
        pico_captures[0].is_default = false;
        pico_captures.insert(
            0,
            AudioEndpoint {
                id: "cable".into(),
                name: "Easy-RVC 虚拟麦克风 (VB-Audio Virtual Cable)".into(),
                is_default: true,
                is_virtual_cable: true,
            },
        );
        let pico_env = AudioEnvironment {
            capture_devices: pico_captures,
            render_devices: vec![AudioEndpoint {
                id: "pico_spk".into(),
                name: "扬声器 (Pico Streaming Speaker)".into(),
                is_default: true,
                is_virtual_cable: false,
            }],
            steamvr_running: true,
            ..Default::default()
        };
        assert_eq!(pico_env.default_physical_mic().unwrap().id, "pico_mic");
        assert_eq!(pico_env.default_physical_speaker().unwrap().id, "pico_spk");
    }
}
