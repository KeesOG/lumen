//! Properties as the vendor's scripts see them before anything sets one at run time.

/// A property: from the area init published (`/dev/__properties__`) once it exists; before that (init itself,
/// host tools) `ro.hardware` and `ro.boot.*` from the kernel command line (`androidboot.*`), else the last
/// `name=value` of the build properties vendor, odm and system ship.
pub fn prop(name: &str) -> Option<String> {
    // init publishes every property, read as root, in the area bionic reads (mode 0444): a program running as its
    // own uid (D38) cannot read a vendor's 0600 build.prop, so the area is the answer once it exists.
    if let Ok(area) = std::fs::read("/dev/__properties__") {
        return props::get(&area, name);
    }
    let boot_key = if name == "ro.hardware" { Some("hardware") } else { name.strip_prefix("ro.boot.") };
    if let Some(k) = boot_key
        && let Some(v) = std::fs::read_to_string("/proc/cmdline").ok().and_then(|c| boot_arg(&c, k))
    {
        return Some(v);
    }
    ["/vendor/build.prop", "/vendor/default.prop", "/odm/etc/build.prop", "/system/build.prop"]
        .iter()
        .find_map(|f| std::fs::read_to_string(f).ok().and_then(|t| build_prop(&t, name)))
}

/// `androidboot.<key>=value` of a kernel command line.
pub fn boot_arg(cmdline: &str, key: &str) -> Option<String> {
    let want = format!("androidboot.{key}=");
    cmdline.split_whitespace().find_map(|w| w.strip_prefix(want.as_str())).map(str::to_string)
}

/// The last `name=value` of a build.prop text (later lines override earlier ones).
pub fn build_prop(text: &str, name: &str) -> Option<String> {
    let mut found = None;
    for l in text.lines() {
        if let Some((k, v)) = l.split_once('=')
            && k.trim() == name
        {
            found = Some(v.trim().to_string());
        }
    }
    found
}

/// `${name}` and `${name:-default}` replaced by `prop`'s values; `None` when one has neither a value nor a
/// default, or a `${` is not closed.
pub fn expand(s: &str, prop: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some((before, after)) = rest.split_once("${") {
        out.push_str(before);
        let (inner, tail) = after.split_once('}')?;
        let value = match inner.split_once(":-") {
            Some((n, default)) => prop(n).unwrap_or_else(|| default.to_string()),
            None => prop(inner)?,
        };
        out.push_str(&value);
        rest = tail;
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion() {
        let p = |n: &str| (n == "ro.g").then(|| "gen4m".to_string());
        assert_eq!(expand("a_${ro.g}.ko", &p).as_deref(), Some("a_gen4m.ko"));
        assert_eq!(expand("${x:-d}/${ro.g}", &p).as_deref(), Some("d/gen4m"));
        assert_eq!(expand("plain", &p).as_deref(), Some("plain"));
        assert_eq!(expand("${x}", &p), None);
        assert_eq!(expand("${unclosed", &p), None);
    }

    #[test]
    fn sources() {
        let c = "console=ttyS0 androidboot.hardware=mt6765 androidboot.hardwarex=no androidboot.slot=";
        assert_eq!(boot_arg(c, "hardware").as_deref(), Some("mt6765"));
        assert_eq!(boot_arg(c, "slot").as_deref(), Some(""));
        assert_eq!(boot_arg(c, "mode"), None);
        let t = "# c\nro.a=1\nro.ab=2\n ro.a = 3 \n";
        assert_eq!(build_prop(t, "ro.a").as_deref(), Some("3"));
        assert_eq!(build_prop(t, "ro.b"), None);
    }
}
