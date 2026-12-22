use crate::config::Config;
use crate::proc;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Machine {
    pub rex_frontmost: Option<bool>,
    pub idle_seconds: Option<u64>,
}

fn parse_bundle(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        let key = key.trim().trim_matches('"');
        if !key.eq_ignore_ascii_case("bundleID") && key != "CFBundleIdentifier" {
            return None;
        }
        let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
        Some(value.to_string())
    })
}

fn parse_idle_nanos(text: &str) -> Option<u64> {
    let line = text.lines().find(|line| line.contains("\"HIDIdleTime\""))?;
    line.split('=').nth(1)?.trim().parse().ok()
}

fn frontmost_bundle() -> Option<String> {
    let front = proc::capture("lsappinfo", &["front"], None).ok()?;
    let info = proc::capture("lsappinfo", &["info", "-only", "bundleid", &front], None).ok()?;
    parse_bundle(&info)
}

fn idle_seconds() -> Option<u64> {
    let report = proc::capture("ioreg", &["-c", "IOHIDSystem"], None).ok()?;
    parse_idle_nanos(&report).map(|nanos| nanos / 1_000_000_000)
}

pub fn sample(config: &Config) -> Machine {
    let rex_frontmost = if config.require_rex_frontmost {
        frontmost_bundle().map(|bundle| bundle == config.rex_bundle_id)
    } else {
        None
    };
    let idle_seconds = if config.idle_after_seconds > 0 && rex_frontmost != Some(false) {
        idle_seconds()
    } else {
        None
    };
    Machine {
        rex_frontmost,
        idle_seconds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_id_is_read_from_lsappinfo_output() {
        let text = "\"CFBundleIdentifier\"=\"com.superlogical.rex\"";
        assert_eq!(parse_bundle(text).as_deref(), Some("com.superlogical.rex"));
        assert_eq!(parse_bundle("no value here"), None);
    }

    #[test]
    fn bundle_id_is_read_from_the_multi_line_lsappinfo_report() {
        let text = "[ NULL ]  ASN:0x0-0x1d11d1: (in front) \n    bundleID=\"com.superlogical.rex\"\n    bundle path=[ NULL ] \n    executable path=[ NULL ] \n !cgsConnection !signalled type=[ NULL ]  flavor=[ NULL ]  Version=[ NULL ]  Arch=!!none ";
        assert_eq!(parse_bundle(text).as_deref(), Some("com.superlogical.rex"));
    }

    #[test]
    fn an_app_without_a_bundle_id_is_unknown_not_another_app() {
        let text = "\"Helper\" ASN:0x0-0x5: (in front) \n    bundleID=[ NULL ] \n    bundle path=\"/Applications/Helper.app\"\n";
        assert_eq!(parse_bundle(text), None);
    }

    #[test]
    fn idle_time_is_read_from_ioreg_output() {
        let text = "  | |   \"IOHIDParameter\" = 1\n  | |   \"HIDIdleTime\" = 426388625\n";
        assert_eq!(parse_idle_nanos(text), Some(426_388_625));
        assert_eq!(parse_idle_nanos("nothing"), None);
    }
}
