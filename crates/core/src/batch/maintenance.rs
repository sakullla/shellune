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

    // Previously saved previews are validated against their exact original command.
    pub(super) fn matches_command(self, command: &str) -> bool {
        const LEGACY_PREVIEW: &str = r#"if command -v apt-get >/dev/null; then apt-get -s --with-new-pkgs upgrade; elif command -v dnf >/dev/null; then dnf check-update || test "$?" = 100; else exit 1; fi"#;
        self.command() == command
            || (self == Self::Preview && command == format!("sh -c '{LEGACY_PREVIEW}'"))
    }

    /// The exact remote command. No password is read from stdin or saved in the task.
    #[must_use]
    pub fn command(self) -> String {
        let body = match self {
            Self::Inspect => {
                r#"test -r /etc/os-release && test -r /proc/sys/kernel/random/boot_id || exit 1; cat /etc/os-release; uname -r; df -h /; command -v apt-get || command -v dnf"#
            }
            Self::Preview => {
                // Keep the machine-readable summary last, even for a long package list.
                r#"export LC_ALL=C
reboot=unknown
if command -v apt-get >/dev/null; then
    out=$(apt-get -s --with-new-pkgs upgrade) || { echo "$out"; exit 1; }
    count=$(printf "%s\n" "$out" | grep -c "^Inst ")
    reboot=no
elif command -v dnf >/dev/null; then
    out=$(dnf -q check-update)
    status=$?
    case "$status" in
        0) count=0 ;;
        100) count=$(printf "%s\n" "$out" | grep -Ec "^[^[:space:]]+\\.[[:alnum:]_]+[[:space:]]+[^[:space:]]+[[:space:]]+[^[:space:]]+")
             test "$count" -gt 0 || count=unknown ;;
        *) echo "$out"; exit "$status" ;;
    esac
else
    echo "APT/DNF unavailable" >&2
    exit 1
fi
test ! -e /run/reboot-required || reboot=yes
printf "%s\nSHELLUNE_UPDATES %s %s\n" "$out" "$count" "$reboot""#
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
