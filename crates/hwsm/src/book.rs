//! What the service manager keeps, apart from the binder so it is tested on the computer: services by
//! `fqName` and instance (registered under every interface of their chain), listeners waiting for
//! registrations (one instance, or every instance when the instance is empty). `S` is how the binder side holds a
//! service or a listener; the book only stores, compares and hands them back.

#[derive(Debug)]
pub struct Book<S> {
    services: Vec<(String, String, S)>,
    listeners: Vec<(String, String, S)>,
}

impl<S> Default for Book<S> {
    fn default() -> Self {
        Book { services: vec![], listeners: vec![] }
    }
}

/// A listener to tell: (listener, fqName, instance).
pub type Tell<S> = (S, String, String);

impl<S: Clone + PartialEq> Book<S> {
    /// Register `service` as `instance` under every name of `chain`; a registration of the same name replaces
    /// the earlier one. Returns who to tell.
    pub fn add(&mut self, chain: &[String], instance: &str, service: S) -> Vec<Tell<S>> {
        let mut tell = vec![];
        for fq in chain {
            self.services.retain(|(f, i, _)| !(f == fq && i == instance));
            self.services.push((fq.clone(), instance.to_string(), service.clone()));
            for (f, i, l) in &self.listeners {
                if f == fq && (i.is_empty() || i == instance) {
                    tell.push((l.clone(), fq.clone(), instance.to_string()));
                }
            }
        }
        tell
    }

    pub fn get(&self, fq: &str, instance: &str) -> Option<&S> {
        self.services.iter().find(|(f, i, _)| f == fq && i == instance).map(|(_, _, s)| s)
    }

    /// Every `fqName/instance`.
    pub fn list(&self) -> Vec<String> {
        self.services.iter().map(|(f, i, _)| format!("{f}/{i}")).collect()
    }

    pub fn instances(&self, fq: &str) -> Vec<String> {
        self.services.iter().filter(|(f, _, _)| f == fq).map(|(_, i, _)| i.clone()).collect()
    }

    /// Add a listener; returns the registrations it is told of at once (preexisting).
    pub fn listen(&mut self, fq: &str, instance: &str, listener: S) -> Vec<Tell<S>> {
        self.listeners.push((fq.to_string(), instance.to_string(), listener.clone()));
        self.services
            .iter()
            .filter(|(f, i, _)| f == fq && (instance.is_empty() || i == instance))
            .map(|(f, i, _)| (listener.clone(), f.clone(), i.clone()))
            .collect()
    }

    pub fn unlisten(&mut self, fq: &str, instance: &str, listener: &S) -> bool {
        let n = self.listeners.len();
        self.listeners.retain(|(f, i, l)| !(f == fq && i == instance && l == listener));
        self.listeners.len() != n
    }

    /// Remove `fq/instance` if `service` is what is registered there.
    pub fn remove(&mut self, fq: &str, instance: &str, service: &S) -> bool {
        let n = self.services.len();
        self.services.retain(|(f, i, s)| !(f == fq && i == instance && s == service));
        self.services.len() != n
    }

    /// Forget everything about `gone` (its process died): the names it was registered as.
    pub fn forget(&mut self, gone: &S) -> Vec<String> {
        let names = self.services.iter().filter(|(_, _, s)| s == gone).map(|(f, i, _)| format!("{f}/{i}")).collect();
        self.services.retain(|(_, _, s)| s != gone);
        self.listeners.retain(|(_, _, l)| l != gone);
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn registration_under_the_chain_tells_listeners() {
        let mut b: Book<u32> = Book::default();
        assert!(b.listen("a@1.0::IA", "", 100).is_empty());
        b.listen("a@1.1::IA", "other", 101);
        let tell = b.add(&chain(&["a@1.1::IA", "a@1.0::IA", "base"]), "default", 7);
        assert_eq!(tell, [(100, "a@1.0::IA".to_string(), "default".to_string())]);
        assert_eq!(b.get("a@1.0::IA", "default"), Some(&7));
        assert_eq!(b.instances("base"), ["default"]);
        // A later one of the same name replaces it.
        b.add(&chain(&["a@1.0::IA"]), "default", 8);
        assert_eq!(b.get("a@1.0::IA", "default"), Some(&8));
        assert_eq!(b.get("a@1.1::IA", "default"), Some(&7));
        // Listening later: told of what is there.
        assert_eq!(b.listen("a@1.1::IA", "", 102), [(102, "a@1.1::IA".to_string(), "default".to_string())]);
    }

    #[test]
    fn death_forgets_services_and_listeners() {
        let mut b: Book<u32> = Book::default();
        b.add(&chain(&["x@1.0::IX", "base"]), "default", 7);
        b.listen("y@1.0::IY", "", 7);
        assert_eq!(b.forget(&7), ["x@1.0::IX/default", "base/default"]);
        assert!(b.list().is_empty());
        assert!(b.add(&chain(&["y@1.0::IY"]), "default", 9).is_empty());
        assert!(!b.remove("y@1.0::IY", "default", &7));
        assert!(b.remove("y@1.0::IY", "default", &9));
    }
}
