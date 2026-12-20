//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! The Wi-Fi chip's power, through the vendor's Wi-Fi HAL (`android.hardware.wifi@1.0::IWifi`, every Treble phone
//! ships one; D76): [`Chip::power_on`] is `IWifi::start`, which loads the vendor's firmware and driver state its own
//! way and makes the network interface (`wlan0`); [`Chip::power_off`] is `IWifi::stop` (what the chip does then is the
//! vendor's: MediaTek's HAL stops its own work and leaves the chip powered and `wlan0` in place). The HAL starts on
//! demand: asking the hwbinder manager for it is what starts it (D3).
//!
//! The reply is the HAL's (foreign): read through the binder crate's checked reader, a `WifiStatus` struct
//! (`uint32 code`, then a `string description`) taken apart with checked reads only.
use std::time::Duration;

use binder::driver::{Error, Remote};
use binder::hidl::ServiceManager;
use binder::parcel::{Parcel, Reader};

mod supplicant;
pub use supplicant::{Supplicant, sleep_filter};

const IWIFI: &str = "android.hardware.wifi@1.0::IWifi";
const INSTANCE: &str = "default";
/// Methods of `IWifi` 1.0, in the order the interface declares them (HIDL numbers them from 1).
const IS_STARTED: u32 = 2;
const START: u32 = 3;
const STOP: u32 = 4;
/// How long a HAL that starts on demand may take to register.
const START_TIME: Duration = Duration::from_secs(5);
/// `WifiStatusCode::SUCCESS`.
const SUCCESS: u32 = 0;
/// The `WifiStatus` struct: `code` at 0, the `description` string's header at 8 (pointer, then its length at 16).
const STATUS_SIZE: usize = 24;
const DESC_LEN_AT: usize = 16;

/// The Wi-Fi chip, through the vendor's HAL.
pub struct Chip {
    _sm: ServiceManager,
    hal: Remote,
}

/// What the HAL answered, in words: its status code and description.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused {
    pub code: u32,
    pub why: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Wi-Fi HAL status {}: {}", self.code, self.why)
    }
}

impl Chip {
    /// The vendor's Wi-Fi HAL, started if it is not running. None: this phone declares no Wi-Fi HAL.
    pub fn open() -> Result<Option<Chip>, String> {
        let sm = ServiceManager::open().map_err(|e| format!("hwbinder: {e}"))?;
        let hal = sm.wait_for(IWIFI, INSTANCE, START_TIME).map_err(|e| format!("{IWIFI}: {e}"))?;
        Ok(hal.map(|hal| Chip { _sm: sm, hal }))
    }

    /// Whether the chip is powered (the HAL started it).
    pub fn is_on(&self) -> Result<bool, String> {
        let r = self.call(IS_STARTED)?;
        let mut p = r.reader();
        p.hidl_status().map_err(|e| e.to_string())?;
        p.bool().map_err(|e| e.0)
    }

    /// Powers the chip and makes its network interface.
    pub fn power_on(&self) -> Result<Result<(), Refused>, String> {
        self.status_call(START)
    }

    /// Stops the HAL's use of the chip (powering it down is the vendor's choice).
    pub fn power_off(&self) -> Result<Result<(), Refused>, String> {
        self.status_call(STOP)
    }

    fn call(&self, code: u32) -> Result<binder::driver::Reply<'_>, String> {
        self.hal
            .call(code, &Parcel::hidl(IWIFI), false)
            .map_err(|e: Error| format!("{IWIFI} call {code}: {e}"))?
            .ok_or_else(|| format!("{IWIFI} call {code}: no reply"))
    }

    fn status_call(&self, code: u32) -> Result<Result<(), Refused>, String> {
        let r = self.call(code)?;
        let mut p = r.reader();
        p.hidl_status().map_err(|e| e.to_string())?;
        status(&mut p)
    }
}

/// A `WifiStatus` from a reply: Ok for SUCCESS, else the code and the HAL's words.
fn status(p: &mut Reader) -> Result<Result<(), Refused>, String> {
    let st = p.buffer().map_err(|e| e.0)?;
    let code = word(st, 0).ok_or("WifiStatus: short struct")?;
    if st.len() < STATUS_SIZE {
        return Err(format!("WifiStatus: {} bytes, not {STATUS_SIZE}", st.len()));
    }
    if code == SUCCESS {
        return Ok(Ok(()));
    }
    let len = word(st, DESC_LEN_AT).ok_or("WifiStatus: short struct")? as usize;
    let why = match p.buffer() {
        Ok(b) => String::from_utf8_lossy(b.get(..len).unwrap_or(b)).trim_end_matches('\0').to_string(),
        Err(_) => String::new(),
    };
    Ok(Err(Refused { code, why }))
}

fn word(b: &[u8], at: usize) -> Option<u32> {
    let w = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([*w.first()?, *w.get(1)?, *w.get(2)?, *w.get(3)?]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_of_a_status_struct() {
        let mut s = [0u8; STATUS_SIZE];
        s[0] = 9;
        s[DESC_LEN_AT] = 4;
        assert_eq!(word(&s, 0), Some(9));
        assert_eq!(word(&s, DESC_LEN_AT), Some(4));
        assert_eq!(word(&s, STATUS_SIZE - 3), None, "a word past the end");
        assert_eq!(word(&[], 0), None);
        assert_eq!(word(&s, usize::MAX), None, "no overflow");
    }
}
