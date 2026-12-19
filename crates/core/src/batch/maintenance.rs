//! Explicit Linux maintenance operations. A free-form command never acquires
//! reconnect or retry behaviour just because its text contains "reboot".

use serde::{Deserialize, Serialize};

/// Built-in operations shown in the review before a maintenance run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceStep {
    /// Report the release, running kernel and disk space. Check the package backend.
    Inspect,
    /// Simulate upgrades without installing packages.
    Preview,
    /// Refresh repositories and apply noninteractive upgrades.
    Upgrade,
    /// Reboot only when the Debian-family reboot marker exists.
    RebootIfNeeded,
    /// Request a reboot and verify a new Linux boot ID.
    Reboot,
    /// Check package consistency and report the active kernel.
    Verify,
}

impl MaintenanceStep {
    /// Whether this step owns a disconnect and a subsequent verified login.
    #[must_use]
    pub fn reboots(self) -> bool {
        matches!(self, Self::Reboot | Self::RebootIfNeeded)
    }

    /// Check prerequisites before an upgrade that includes a later reboot.
    #[must_use]
    pub fn reboot_check(self) -> Option<&'static str> {
        match self {
            Self::Reboot => Some("test -d /run/systemd/system && command -v systemctl"),
            Self::RebootIfNeeded => {
                Some("test -d /run/systemd/system && command -v systemctl && command -v apt-get")
            }
            _ => None,
        }
    }

    /// The exact remote command. No password is read from stdin or saved in the task.
    #[must_use]
    pub fn command(self) -> String {
        let body = match self {
            Self::Inspect => {
                r#"test -r /etc/os-release && test -r /proc/sys/kernel/random/boot_id || exit 1; cat /etc/os-release; uname -r; df -h /; command -v apt-get || command -v dnf"#
            }
            Self::Preview => {
                r#"if command -v apt-get >/dev/null; then apt-get -s --with-new-pkgs upgrade; elif command -v dnf >/dev/null; then dnf check-update || test "$?" = 100; else exit 1; fi"#
            }
            Self::Upgrade => {
                r#"if command -v apt-get >/dev/null; then apt-get -o APT::Update::Error-Mode=any update && DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=a apt-get -y --no-remove --with-new-pkgs -o Dpkg::Options::=--force-confold upgrade; elif command -v dnf >/dev/null; then dnf -y upgrade --refresh; else exit 1; fi"#
            }
            Self::RebootIfNeeded => {
                r#"if ! command -v apt-get >/dev/null; then echo "Automatic reboot detection requires APT" >&2; exit 1; fi; if test ! -e /run/reboot-required; then echo "No reboot requested by packages"; exit 42; fi; systemctl reboot"#
            }
            Self::Reboot => "systemctl reboot",
            Self::Verify => {
                r#"uname -r; uptime; if command -v apt-get >/dev/null; then audit=$(dpkg --audit) && echo "$audit" && test -z "$audit" && apt-get check; elif command -v dnf >/dev/null; then dnf check; else exit 1; fi"#
            }
        };
        if matches!(self, Self::Inspect | Self::Preview) {
            format!("sh -c '{body}'")
        } else {
            format!(
                r#"sh -c 'if [ "$(id -u)" = 0 ]; then exec sh -c "$1"; else exec sudo -n sh -c "$1"; fi' sh '{body}'"#
            )
        }
    }
}
