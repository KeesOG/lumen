//! appd (D50 (2), D54): installs `.lum` apps, keeps the list across boots, starts an app into its sandbox (D10) and
//! hands its D40 socket to the client that asked (the shell, which only draws). Its protocol is
//! `appproto::appd`, generated from `schema/appd.schema`, on [`SOCKET`].

pub mod image;
pub mod launch;
pub mod store;

use appproto::appd::Msg;

/// The socket appd listens on.
pub const SOCKET: &str = "/dev/lumen/appd";
/// Installed apps: `<DATA>/list` and `<DATA>/<id>/app.lum`.
pub const DATA: &str = "/data/apps";
/// Where each installed app's image is mounted: `<MOUNTS>/<id>`.
pub const MOUNTS: &str = "/apps";

/// The user's files, the ones a picker offers (D64).
pub const USER_FILES: &str = "/data/files";
/// The grant log (D40: every grant in one place; the dashboard of D23 reads it).
pub const GRANTS: &str = "/data/apps/grants";
/// The most files a picker is offered.
pub const MAX_FILES: usize = 1000;

/// A user file's name a picker may offer and a client may pick: one plain, visible name, printable, ≤ 255 bytes.
pub fn plain_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 255 && !n.starts_with('.') && !n.chars().any(|c| c == '/' || c.is_control())
}

/// One line of the grant log: when (unix seconds), which app, what, and how.
pub fn grant_line(secs: u64, app: &str, file: &str) -> String {
    format!("{secs} {app} file {file:?} read\n")
}

/// Each installed app's own data folder, `<APP_DATA>/<id>` (D64): owned by the app's uid, 0700.
pub const APP_DATA: &str = "/data/app-data";

/// Who may ask what, by the uid the kernel gives for the client (D40). Installing and removing apps: root only
/// (tools over the bridge in developer mode, D62). Listing, starting and stopping: root, and the shell's uid (D83).
pub fn may(uid: u32, shell_uid: Option<u32>, m: &Msg) -> bool {
    match m {
        Msg::Install(_) | Msg::Uninstall(_) => uid == 0,
        Msg::List(_) | Msg::Start(_) | Msg::Stop(_) | Msg::Files(_) | Msg::Pick(_) => {
            uid == 0 || Some(uid) == shell_uid
        }
        _ => false, // appd's own answers
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use appproto::appd::*;

    #[test]
    fn only_root_installs_and_apps_ask_nothing() {
        let install = Msg::Install(Install { file: None });
        let start = Msg::Start(Start { id: "a.b.c".into() });
        assert!(may(0, None, &install) && may(0, None, &start));
        assert!(!may(8050, Some(8050), &install) && may(8050, Some(8050), &start));
        for app in launch::APP_IDS {
            assert!(!may(app, Some(8050), &start) && !may(app, Some(8050), &install));
        }
        assert!(!may(0, None, &Msg::Done(Done {})));
        // An app cannot pick for itself: only the shell (the user's hand) can.
        let pick = Msg::Pick(Pick { pid: 1, name: "x".into() });
        assert!(may(8050, Some(8050), &pick) && !may(8101, Some(8050), &pick));
    }

    #[test]
    fn picker_names_are_plain_and_the_log_one_line() {
        for ok in ["note.txt", "Photo 1.png", "ünïcode"] {
            assert!(plain_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", ".hidden", "a/b", "../x", "a\nb", "a\u{7f}", &"n".repeat(256)] {
            assert!(!plain_name(bad), "{bad:?}");
        }
        let l = grant_line(5, "org.x.y", "a \"b\"");
        assert_eq!(l.matches('\n').count(), 1);
        assert!(l.starts_with("5 org.x.y file "));
    }
}
