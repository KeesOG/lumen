//! What the service manager knows: registered services and who waits to hear of them. `H` is a held binder
//! (equal when it is the same remote object), so this is tested without a binder device.
use std::collections::BTreeMap;

/// A registered service.
#[derive(Debug, Clone, PartialEq)]
pub struct Service<H> {
    pub binder: H,
    /// The stability word it came with, handed on with it.
    pub word: u32,
    /// Who registered it (`ServiceDebugInfo.debugPid`).
    pub pid: i32,
    /// `addService`'s dumpPriority flags.
    pub priority: i32,
}

#[derive(Debug)]
pub struct Registry<H> {
    services: BTreeMap<String, Service<H>>,
    callbacks: BTreeMap<String, Vec<H>>,
}

impl<H> Default for Registry<H> {
    fn default() -> Registry<H> {
        Registry { services: BTreeMap::new(), callbacks: BTreeMap::new() }
    }
}

/// libbinder's rule for a service name: 1 to 127 of `[A-Za-z0-9_.-/]`.
pub fn valid_name(name: &str) -> bool {
    (1..=127).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

impl<H: Clone + PartialEq> Registry<H> {
    /// Register (a name registered again is replaced). Returns the callbacks to tell.
    pub fn add(&mut self, name: &str, s: Service<H>) -> Vec<H> {
        self.services.insert(name.to_string(), s);
        self.callbacks.get(name).cloned().unwrap_or_default()
    }

    pub fn get(&self, name: &str) -> Option<&Service<H>> {
        self.services.get(name)
    }

    /// Names whose priority flags meet `priority` (every name for `DUMP_FLAG_PRIORITY_ALL`).
    pub fn list(&self, priority: i32) -> Vec<String> {
        let all = priority & binder::aidl::PRIORITY_ALL == binder::aidl::PRIORITY_ALL;
        self.services.iter().filter(|(_, s)| all || s.priority & priority != 0).map(|(n, _)| n.clone()).collect()
    }

    /// Wait to hear of `name`; the service when it is already there (the caller tells the callback at once).
    pub fn listen(&mut self, name: &str, cb: H) -> Option<&Service<H>> {
        let list = self.callbacks.entry(name.to_string()).or_default();
        if !list.contains(&cb) {
            list.push(cb);
        }
        self.services.get(name)
    }

    pub fn unlisten(&mut self, name: &str, cb: &H) -> bool {
        let Some(list) = self.callbacks.get_mut(name) else { return false };
        let before = list.len();
        list.retain(|c| c != cb);
        let found = list.len() != before;
        if list.is_empty() {
            self.callbacks.remove(name);
        }
        found
    }

    /// Unregister `name` if `binder` is what it names.
    pub fn remove(&mut self, name: &str, binder: &H) -> bool {
        if self.services.get(name).is_some_and(|s| s.binder == *binder) {
            self.services.remove(name);
            return true;
        }
        false
    }

    /// A remote object died: drop it as a service and as a callback. Returns the service names it had.
    pub fn forget(&mut self, gone: &H) -> Vec<String> {
        let names: Vec<String> =
            self.services.iter().filter(|(_, s)| s.binder == *gone).map(|(n, _)| n.clone()).collect();
        names.iter().for_each(|n| {
            self.services.remove(n);
        });
        self.callbacks.retain(|_, list| {
            list.retain(|c| c != gone);
            !list.is_empty()
        });
        names
    }

    /// (name, pid) of every service.
    pub fn debug(&self) -> Vec<(String, i32)> {
        self.services.iter().map(|(n, s)| (n.clone(), s.pid)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(binder: u32) -> Service<u32> {
        Service { binder, word: 0, pid: 100, priority: 8 }
    }

    #[test]
    fn names() {
        assert!(valid_name("android.hardware.power.IPower/default"));
        assert!(valid_name("vendor.mtk-x_y"));
        assert!(!valid_name(""));
        assert!(!valid_name("a b"));
        assert!(!valid_name(&"a".repeat(128)));
    }

    #[test]
    fn register_listen_die() {
        let mut r = Registry::default();
        assert!(r.listen("a", 9).is_none());
        assert!(r.listen("a", 9).is_none());
        assert_eq!(r.add("a", svc(1)), vec![9], "a callback is told once, however often it listened");
        assert_eq!(r.listen("a", 8).map(|s| s.binder), Some(1));
        assert_eq!(r.add("b", Service { priority: 1, ..svc(1) }), Vec::<u32>::new());
        assert_eq!(r.list(15), ["a", "b"]);
        assert_eq!(r.list(1), ["b"]);
        assert!(!r.remove("a", &2), "only the binder that holds the name unregisters it");
        assert_eq!(r.forget(&1), ["a", "b"]);
        assert!(r.get("a").is_none());
        assert_eq!(r.forget(&9), Vec::<String>::new());
        assert!(r.unlisten("a", &8));
        assert!(!r.unlisten("a", &9), "a dead callback is gone");
    }
}
