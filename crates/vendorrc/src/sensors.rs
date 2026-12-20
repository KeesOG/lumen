//! Vendor edge (D78): the ids the vendor's sensor code runs with, read from the script of its sensor service.
//!
//! Lumen loads the vendor's sensor module itself (D116, the `sensors` crate); the module opens the nodes the
//! vendor gave its own sensor service (MediaTek: `/dev/m_acc_misc`, its sysfs files, `system:system` 0660). So
//! Lumen's sensor service gets the groups that script names: the user (as a group: Android gives each fixed user a
//! group of the same id) and its groups.
use crate::{Names, Scripts};

/// The HAL package Android's sensor stack starts.
pub const PACKAGE: &str = "android.hardware.sensors";

/// The groups the vendor's sensor service runs with; empty when the phone has none.
pub fn groups(scripts: &Scripts, names: &Names) -> Vec<u32> {
    let Some(svc) = scripts.services.iter().find(|s| s.serves_package(PACKAGE)) else { return vec![] };
    let mut out: Vec<u32> =
        svc.user.iter().chain(&svc.groups).filter_map(|n| names.id(n)).filter(|&g| g != 0).collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sensor_services_user_and_groups() {
        let mut s = Scripts::default();
        s.parse(
            "/vendor/etc/init/sensors.rc",
            "service vendor.sensors-hal-2-0 /vendor/bin/hw/android.hardware.sensors@2.0-service-mediatek\n    class main\n    user system\n    group system input\n",
        );
        s.parse("/vendor/etc/init/other.rc", "service x /vendor/bin/x\n    user root\n    group root\n");
        assert_eq!(groups(&s, &Names::default()), vec![1000, 1004]);
        // No sensor service: nothing.
        let mut none = Scripts::default();
        none.parse("/vendor/etc/init/other.rc", "service x /vendor/bin/x\n    user system\n");
        assert!(groups(&none, &Names::default()).is_empty());
    }
}
