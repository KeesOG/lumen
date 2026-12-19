//! Vendor edge (D78): the control groups Android's init makes before any script runs. The vendor's scripts
//! (`writepid`, writes to a group's files), its HAL processes and the maker's scheduler code in the kernel
//! expect them at Android's paths (D113: the vendor's drivers get what Android gives them). Which are made is
//! read from the kernel (`/proc/cgroups`: the controllers it has and has not placed elsewhere) and from the
//! scripts (every group they name); the paths and the base groups are Android's own (its `cgroups.json` and
//! `init.rc`).

use crate::script::Scripts;

/// A controller's place: the kernel's name for it, where Android mounts it, the filesystem type (Android
/// mounts `cpuset` by its own type, which names the files without a prefix), and the groups Android's init
/// makes in it.
const PLACES: [(&str, &str, &str, &[&str]); 4] = [
    ("cpuset", "/dev/cpuset", "cpuset", &["foreground", "background", "system-background", "top-app", "restricted"]),
    ("cpu", "/dev/cpuctl", "cgroup", &[]),
    ("schedtune", "/dev/stune", "cgroup", &["foreground", "background", "top-app", "rt"]),
    ("blkio", "/dev/blkio", "cgroup", &["background"]),
];

/// One hierarchy to mount and the groups to make in it (paths under `path`, parents before children).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hierarchy {
    pub controller: &'static str,
    pub path: &'static str,
    pub fstype: &'static str,
    pub groups: Vec<String>,
}

/// The hierarchies to make on a kernel whose `/proc/cgroups` reads `proc_cgroups`, for `scripts`.
pub fn plan(proc_cgroups: &str, scripts: &Scripts) -> Vec<Hierarchy> {
    // `#subsys_name hierarchy num_cgroups enabled`: enabled, and in no hierarchy yet (0).
    let free = |name: &str| {
        proc_cgroups.lines().any(|l| {
            let mut w = l.split_whitespace();
            w.next() == Some(name) && w.next() == Some("0") && w.nth(1) == Some("1")
        })
    };
    let words = scripts
        .services
        .iter()
        .flat_map(|s| s.writepid.iter())
        .chain(scripts.actions.iter().flat_map(|a| a.commands.iter().flatten()));
    let named: Vec<&str> = words.map(String::as_str).collect();
    PLACES
        .iter()
        .filter(|(c, ..)| free(c))
        .map(|&(controller, path, fstype, base)| {
            let mut groups: Vec<String> = base.iter().map(|g| g.to_string()).collect();
            for w in &named {
                // `<path>/<group>[/<group>…]/<file>`: every directory on the way is a group.
                let Some(rest) = w.strip_prefix(path).and_then(|r| r.strip_prefix('/')) else { continue };
                let parts: Vec<&str> = rest.split('/').collect();
                let dirs = parts.split_last().map_or(&[][..], |(_, d)| d);
                if dirs.iter().any(|d| d.is_empty() || *d == "." || *d == ".." || d.contains('$')) {
                    continue;
                }
                for n in 1..=dirs.len() {
                    let g = dirs.get(..n).map(|d| d.join("/")).unwrap_or_default();
                    if !groups.contains(&g) {
                        groups.push(g);
                    }
                }
            }
            Hierarchy { controller, path, fstype, groups }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KERNEL: &str = "#subsys_name\thierarchy\tnum_cgroups\tenabled\ncpuset\t0\t1\t1\ncpu\t0\t1\t1\n\
                          cpuacct\t0\t1\t1\nschedtune\t0\t1\t1\nfreezer\t3\t1\t1\nblkio\t0\t1\t0\n";

    #[test]
    fn the_kernel_says_which_and_the_scripts_add_their_groups() {
        let mut s = Scripts::default();
        s.parse(
            "x.rc",
            "service cam /vendor/bin/cam\n    writepid /dev/cpuset/camera-daemon/tasks /dev/stune/top-app/tasks\n\
             on boot\n    write /dev/cpuset/camera-daemon/dedicated/cpus 0-3\n    write /dev/cpuset/../etc/x 1\n    \
             write /dev/cpuset/${ro.x}/cpus 1\n    write /dev/blkio/odd/tasks 1\n    write /dev/stune/tasks 1\n",
        );
        let p = plan(KERNEL, &s);
        let names: Vec<&str> = p.iter().map(|h| h.controller).collect();
        assert_eq!(names, ["cpuset", "cpu", "schedtune"], "blkio is off in this kernel");
        let set = p.iter().find(|h| h.controller == "cpuset").unwrap();
        assert_eq!((set.path, set.fstype), ("/dev/cpuset", "cpuset"));
        assert_eq!(
            set.groups,
            [
                "foreground",
                "background",
                "system-background",
                "top-app",
                "restricted",
                "camera-daemon",
                "camera-daemon/dedicated"
            ]
        );
        assert_eq!(
            p.iter().find(|h| h.controller == "schedtune").unwrap().groups,
            ["foreground", "background", "top-app", "rt"]
        );
        // A kernel with everything in one new-style hierarchy, or a file that is not the kernel's: nothing.
        assert!(plan("cpuset\t1\t5\t1\ncpu\t1\t5\t1\n", &s).is_empty());
        assert!(plan("", &s).is_empty() && plan("cpuset 0\n\0\u{1}garbage", &s).is_empty());
    }
}
