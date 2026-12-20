//! Motion sensors (D130): which way is down, for the light on glass (D121) and nothing else an app can see (D90).
//!
//! One trait, [`Motion`], with a backend per kind of phone, picked from what the phone has (D15): the kernel's
//! standard IIO files (mainline drivers), else the vendor's own sensor module loaded in this process (the
//! module Android's sensor HAL wraps; [`hal`], vendor edge D78). Phones whose vendor ships only a binderized
//! sensor service (HIDL 2.x, AIDL) need a third backend: not yet.
//!
//! Gravity is in the phone's own axes as the screen stands in its natural orientation, in m/s²: x to the right,
//! y to the top, z out of the screen; a phone held upright reads about (0, 9.8, 0).

pub mod hal;
pub mod iio;
pub mod light;

/// Gravity in the phone's axes (m/s²).
pub type Gravity = [f32; 3];

/// A source of gravity readings.
pub trait Motion: Send {
    /// What it is, for the log.
    fn name(&self) -> String;
    /// The next reading: waits until there is one (about `rate` a second as asked when opened).
    fn next(&mut self) -> Result<Gravity, String>;
    /// Turns the sensor on or off (off: it uses no power and [`Motion::next`] is not called).
    fn set_active(&mut self, on: bool) -> Result<(), String> {
        let _ = on;
        Ok(())
    }
}

/// The best source this phone has, reading about `rate` times a second.
pub fn open(rate: u32) -> Result<Box<dyn Motion>, String> {
    let rate = rate.clamp(1, 200);
    let mut why = vec![];
    match iio::Iio::find(std::path::Path::new(iio::ROOT), rate) {
        Ok(s) => return Ok(Box::new(s)),
        Err(e) => why.push(format!("iio: {e}")),
    }
    match hal::Module::open(rate) {
        Ok(s) => return Ok(Box::new(s)),
        Err(e) => why.push(format!("vendor module: {e}")),
    }
    Err(why.join("; "))
}

/// A reading only if it is one: finite and no stronger than any phone's sensor range (16 g).
pub fn checked(g: Gravity) -> Option<Gravity> {
    g.iter().all(|v| v.is_finite() && v.abs() <= 16.0 * 9.81).then_some(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_readings_pass() {
        assert_eq!(checked([0.0, 9.8, 0.1]), Some([0.0, 9.8, 0.1]));
        assert_eq!(checked([f32::NAN, 9.8, 0.0]), None);
        assert_eq!(checked([0.0, f32::INFINITY, 0.0]), None);
        assert_eq!(checked([0.0, 1e6, 0.0]), None);
    }
}
