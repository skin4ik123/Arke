//! What the taskbar's quick settings button shows, as Windows 11's does: whether the computer
//! reaches the internet, only the local network, or nothing, through a cable, Wi-Fi or a mobile
//! network, and the speakers' volume and mute.

use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::NetworkListManager::{
    INetworkListManager, NLM_CONNECTIVITY_IPV4_INTERNET, NLM_CONNECTIVITY_IPV4_LOCALNETWORK,
    NLM_CONNECTIVITY_IPV4_SUBNET, NLM_CONNECTIVITY_IPV6_INTERNET,
    NLM_CONNECTIVITY_IPV6_LOCALNETWORK, NetworkListManager,
};
use windows::Win32::Networking::WinSock::AF_UNSPEC;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

use crate::windows::fileops::Com;

/// How far the network reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The internet.
    Internet,
    /// A network, but not the internet (a ship's network with the satellite link down, say).
    Local,
    /// No network.
    None,
}

/// What the network goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medium {
    /// A cable (or anything that isn't radio).
    Wired,
    /// Wi-Fi.
    Wireless,
    /// A mobile network.
    Cellular,
}

/// The speakers' volume.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Volume {
    /// 0 to 1.
    pub level: f32,
    /// Muted.
    pub muted: bool,
}

/// What the quick settings button shows now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// `None` when the network couldn't be asked.
    pub reach: Option<Reach>,
    /// What the connection with a gateway goes through; `None` without one.
    pub medium: Option<Medium>,
    /// The name of the network connected to (a Wi-Fi's name, "Network 2"), for the tip.
    pub network: Option<String>,
    /// `None` without speakers (no output device).
    pub volume: Option<Volume>,
    /// `None` without a battery (a desktop PC).
    pub battery: Option<Battery>,
}

/// A laptop's battery, as Windows' taskbar shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    /// Charge left, in percent (0-100).
    pub percent: u8,
    /// Plugged in (charging, or full on the charger).
    pub plugged: bool,
}

/// The status now. Background thread: asks Windows' network list and the default output device.
pub fn status() -> Status {
    let Ok(_com) = Com::init() else {
        return Status::default();
    };
    Status {
        reach: reach(),
        medium: medium(),
        network: network_name(),
        volume: volume(),
        battery: battery(),
    }
}

/// The battery, if the PC has one: `GetSystemPowerStatus`, which costs no device call.
fn battery() -> Option<Battery> {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: `power` outlives the call, which only fills it.
    unsafe { GetSystemPowerStatus(&raw mut power) }.ok()?;
    battery_of(
        power.BatteryFlag,
        power.BatteryLifePercent,
        power.ACLineStatus,
    )
}

/// The battery from `SYSTEM_POWER_STATUS`'s fields: none when the flag says there is none (128)
/// or doesn't know (255), or the charge is unknown (255).
fn battery_of(flag: u8, percent: u8, line: u8) -> Option<Battery> {
    if flag == 255 || flag & 128 != 0 || percent > 100 {
        return None;
    }
    Some(Battery {
        percent,
        plugged: line == 1,
    })
}

/// The name of the first network connected to, as Windows names it.
fn network_name() -> Option<String> {
    use windows::Win32::Networking::NetworkListManager::{INetwork, NLM_ENUM_NETWORK_CONNECTED};
    // SAFETY: COM is initialized on this thread; NetworkListManager is Windows' own.
    let list: INetworkListManager =
        unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) }.ok()?;
    // SAFETY: a COM call on the list got above.
    let networks = unsafe { list.GetNetworks(NLM_ENUM_NETWORK_CONNECTED) }.ok()?;
    let mut first: [Option<INetwork>; 1] = [None];
    // SAFETY: `first` outlives the call, which fills at most its one slot.
    unsafe { networks.Next(&mut first, None) }.ok()?;
    let [Some(network)] = first else {
        return None;
    };
    // SAFETY: a COM call on the network the enumeration gave.
    let name = unsafe { network.GetName() }.ok()?.to_string();
    (!name.is_empty()).then_some(name)
}

fn reach() -> Option<Reach> {
    // SAFETY: COM is initialized on this thread; NetworkListManager is Windows' own.
    let list: INetworkListManager =
        unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) }.ok()?;
    // SAFETY: a COM call on the list got above.
    let flags = unsafe { list.GetConnectivity() }.ok()?.0;
    Some(reach_of(flags))
}

/// The reach `NLM_CONNECTIVITY` flags tell.
const fn reach_of(flags: i32) -> Reach {
    let internet = NLM_CONNECTIVITY_IPV4_INTERNET.0 | NLM_CONNECTIVITY_IPV6_INTERNET.0;
    let local = NLM_CONNECTIVITY_IPV4_LOCALNETWORK.0
        | NLM_CONNECTIVITY_IPV6_LOCALNETWORK.0
        | NLM_CONNECTIVITY_IPV4_SUBNET.0;
    if flags & internet != 0 {
        Reach::Internet
    } else if flags & local != 0 {
        Reach::Local
    } else {
        Reach::None
    }
}

/// The interface types (`IF_TYPE_*`) of Wi-Fi and of mobile networks.
const WIRELESS: u32 = 71;
const CELLULAR: [u32; 2] = [243, 244];

/// What the adapters that are up and have a gateway go through.
fn medium() -> Option<Medium> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    // u64s: the adapters' records are aligned for their pointers.
    let mut buffer: Vec<u64> = vec![0; size as usize / 8];
    let mut read = false;
    for _ in 0..3 {
        // SAFETY: `buffer` is writable for `size` bytes; on overflow `size` says how many are
        // needed.
        let code = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC.0),
                flags,
                None,
                Some(buffer.as_mut_ptr().cast()),
                &raw mut size,
            )
        };
        if code == ERROR_BUFFER_OVERFLOW.0 {
            buffer = vec![0; (size as usize).div_ceil(8)];
            continue;
        }
        read = code == 0;
        break;
    }
    if !read {
        return None;
    }
    let mut types = Vec::new();
    let mut at = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !at.is_null() {
        // SAFETY: a record of the list GetAdaptersAddresses wrote into `buffer`, which outlives
        // the walk; `Next` is null after the last.
        let adapter = unsafe { &*at };
        if adapter.OperStatus == IfOperStatusUp && !adapter.FirstGatewayAddress.is_null() {
            types.push(adapter.IfType);
        }
        at = adapter.Next;
    }
    medium_of(&types)
}

/// The interface types of tunnels (VPNs such as WireGuard, PPP dial-ups): they run over another
/// adapter, which is the one shown.
const TUNNELS: [u32; 3] = [23, 53, 131];

/// What Windows shows for adapters of `types` with a gateway: a cable over Wi-Fi over a mobile
/// network, as the route through a cable is preferred. A VPN shows what it runs over (a cable
/// when only the VPN is seen).
fn medium_of(types: &[u32]) -> Option<Medium> {
    let real: Vec<u32> = types
        .iter()
        .copied()
        .filter(|t| !TUNNELS.contains(t))
        .collect();
    if real.is_empty() {
        return (!types.is_empty()).then_some(Medium::Wired);
    }
    let kinds = real.into_iter().map(|t| {
        if t == WIRELESS {
            Medium::Wireless
        } else if CELLULAR.contains(&t) {
            Medium::Cellular
        } else {
            Medium::Wired
        }
    });
    kinds.min_by_key(|kind| match kind {
        Medium::Wired => 0,
        Medium::Wireless => 1,
        Medium::Cellular => 2,
    })
}

fn volume() -> Option<Volume> {
    // SAFETY: COM is initialized on this thread; MMDeviceEnumerator is Windows' own.
    let devices: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    // SAFETY: a COM call on the enumerator; no device fails it.
    let speakers = unsafe { devices.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
    // SAFETY: a COM call on the device got above.
    let endpoint: IAudioEndpointVolume = unsafe { speakers.Activate(CLSCTX_ALL, None) }.ok()?;
    // SAFETY: COM calls on the endpoint got above.
    let level = unsafe { endpoint.GetMasterVolumeLevelScalar() }.ok()?;
    // SAFETY: as above.
    let muted = unsafe { endpoint.GetMute() }.ok()?.as_bool();
    Some(Volume { level, muted })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A desktop PC has no battery; a laptop's charge and charger read as Windows reports them.
    #[test]
    fn batteries_read_as_windows_reports_them() {
        assert_eq!(battery_of(128, 255, 1), None, "no battery");
        assert_eq!(battery_of(255, 255, 255), None, "unknown");
        assert_eq!(
            battery_of(8, 57, 1),
            Some(Battery {
                percent: 57,
                plugged: true
            })
        );
        assert_eq!(
            battery_of(0, 100, 0),
            Some(Battery {
                percent: 100,
                plugged: false
            })
        );
    }

    #[test]
    fn internet_wins_over_a_local_network() {
        assert_eq!(reach_of(0x20 | 0x40), Reach::Internet);
        assert_eq!(reach_of(0x400), Reach::Internet);
        assert_eq!(reach_of(0x20), Reach::Local);
        assert_eq!(reach_of(0x10), Reach::Local);
        assert_eq!(reach_of(0x1), Reach::None);
    }

    #[test]
    fn a_cable_shows_over_wifi_and_wifi_over_a_mobile_network() {
        assert_eq!(medium_of(&[71, 6]), Some(Medium::Wired));
        assert_eq!(medium_of(&[243, 71]), Some(Medium::Wireless));
        assert_eq!(medium_of(&[244]), Some(Medium::Cellular));
        assert_eq!(medium_of(&[]), None);
    }

    #[test]
    fn a_vpn_shows_what_it_runs_over() {
        // WireGuard (53) over Wi-Fi, a tunnel (131) over a mobile network.
        assert_eq!(medium_of(&[53, 71]), Some(Medium::Wireless));
        assert_eq!(medium_of(&[131, 243]), Some(Medium::Cellular));
        assert_eq!(medium_of(&[23]), Some(Medium::Wired));
    }
}
