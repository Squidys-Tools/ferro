//! Mojang's library/argument rules: the last matching rule wins, no match means "disallow".

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Allow,
    Disallow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub action: Action,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsRule {
    pub name: Option<String>,
    pub arch: Option<String>,
    /// Legacy regex such as `^10\.`; only prefix patterns are used in practice.
    pub version: Option<String>,
    pub version_range: Option<VersionRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionRange {
    pub min: Option<String>,
    pub max: Option<String>,
}

/// What the rules are evaluated against. `os_name` uses Mojang's vocabulary (`windows`/`osx`/`linux`, see
/// `sys::MOJANG_OS_NAME`) and `arch` the Rust target arch spelling; both are plain data (not `cfg!` reads at
/// the match site) so tests can evaluate the rules exactly as another OS or architecture would — and so a
/// future Rosetta-translated launch can evaluate them for the x86_64 JVM the plan actually targets.
#[derive(Debug, Clone)]
pub struct Env {
    pub os_name: &'static str,
    pub arch: &'static str,
    pub os_version: (u32, u32, u32),
    pub features: HashSet<&'static str>,
}

impl Env {
    pub fn current() -> Self {
        Self {
            os_name: crate::sys::MOJANG_OS_NAME,
            arch: std::env::consts::ARCH,
            os_version: crate::sys::os_version(),
            features: HashSet::new(),
        }
    }
}

pub fn allowed(rules: &[Rule], env: &Env) -> bool {
    if rules.is_empty() {
        return true;
    }
    rules.iter().fold(false, |acc, rule| if rule.matches(env) { rule.action == Action::Allow } else { acc })
}

impl Rule {
    fn matches(&self, env: &Env) -> bool {
        self.os.as_ref().is_none_or(|os| os.matches(env))
            && self
                .features
                .as_ref()
                .is_none_or(|f| f.iter().all(|(name, want)| env.features.contains(name.as_str()) == *want))
    }
}

impl OsRule {
    fn matches(&self, env: &Env) -> bool {
        // The critical comparison of the whole port: `"osx"` in a rule must match this host being macOS.
        let name_ok = self.name.as_deref().is_none_or(|n| n == env.os_name);
        let arch_ok = self.arch.as_deref().is_none_or(|a| match a {
            "x86" => env.arch == "x86",
            "arm64" | "aarch64" => env.arch == "aarch64",
            "x86_64" | "amd64" => env.arch == "x86_64",
            _ => false,
        });
        let (maj, min, build) = env.os_version;
        let current = format!("{maj}.{min}.{build}");
        let version_ok = self.version.as_deref().is_none_or(|re| {
            let prefix = re.trim_start_matches('^').replace("\\.", ".");
            current.starts_with(prefix.trim_end_matches(".*"))
        });
        let parse = |s: &str| -> (u32, u32, u32) {
            let mut it = s.split('.').map(|p| p.parse().unwrap_or(0));
            (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
        };
        let range_ok = self.version_range.as_ref().is_none_or(|r| {
            r.min.as_deref().is_none_or(|m| env.os_version >= parse(m))
                && r.max.as_deref().is_none_or(|m| env.os_version < parse(m))
        });
        name_ok && arch_ok && version_ok && range_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows 11 x86_64, the environment the launcher originally shipped for.
    fn windows_env() -> Env {
        Env { os_name: "windows", arch: "x86_64", os_version: (10, 0, 26100), features: HashSet::new() }
    }

    /// macOS 26.x on Apple Silicon. The 26.x major deliberately exercises that legacy `^10\.` version rules
    /// must not match a modern macOS.
    fn macos_env() -> Env {
        Env { os_name: "osx", arch: "aarch64", os_version: (26, 6, 2), features: HashSet::new() }
    }

    fn rules(json: &str) -> Vec<Rule> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn os_and_range_rules() {
        let env = windows_env();
        assert!(allowed(&[], &env));
        assert!(allowed(&rules(r#"[{"action":"allow","os":{"name":"windows"}}]"#), &env));
        assert!(!allowed(&rules(r#"[{"action":"allow","os":{"name":"osx"}}]"#), &env));
        assert!(!allowed(&rules(r#"[{"action":"allow"},{"action":"disallow","os":{"name":"windows"}}]"#), &env));
        assert!(allowed(&rules(r#"[{"action":"allow","os":{"name":"windows","versionRange":{"min":"10.0.17134"}}}]"#), &env));
        assert!(!allowed(&rules(r#"[{"action":"allow","os":{"name":"windows","versionRange":{"max":"10.0.17134"}}}]"#), &env));
        assert!(!allowed(&rules(r#"[{"action":"allow","os":{"arch":"x86"}}]"#), &env));
    }

    #[test]
    fn osx_rules_match_only_on_osx() {
        let osx_rule = rules(r#"[{"action":"allow","os":{"name":"osx"}}]"#);
        assert!(allowed(&osx_rule, &macos_env()));
        assert!(!allowed(&osx_rule, &windows_env()));

        // `-XstartOnFirstThread`'s exact rule from real version JSONs.
        let first_thread = rules(r#"[{"action":"allow","os":{"name":"osx"}}]"#);
        assert!(allowed(&first_thread, &macos_env()), "the GLFW first-thread flag must survive the osx switch");

        // A rule sequence like LWJGL 3.2.x's: allowed everywhere, then disallowed on osx.
        let not_osx = rules(r#"[{"action":"allow"},{"action":"disallow","os":{"name":"osx"}}]"#);
        assert!(allowed(&not_osx, &windows_env()));
        assert!(!allowed(&not_osx, &macos_env()));
    }

    #[test]
    fn legacy_osx_version_prefixes_never_match_a_modern_macos() {
        // 1.8–1.12-era JSONs carry osx rules like `^10\.` (Mac OS X 10.x). macOS 11+ and the 26.x series
        // must not match them, and an actual 10.x report (a very old Mac or Rosetta-era host) must.
        let legacy = rules(r#"[{"action":"allow","os":{"name":"osx","version":"^10\\."}}]"#);
        assert!(!allowed(&legacy, &macos_env()));
        let mut catalina = macos_env();
        catalina.os_version = (10, 15, 7);
        assert!(allowed(&legacy, &catalina));

        // The Windows `^10\.` rule in the same files keeps working on Windows and is silent on macOS.
        let windows10 = rules(r#"[{"action":"allow","os":{"name":"windows","version":"^10\\."}}]"#);
        assert!(allowed(&windows10, &windows_env()));
        assert!(!allowed(&windows10, &macos_env()));
    }

    #[test]
    fn arch_rules_follow_the_env_not_the_host() {
        let x86_args = rules(r#"[{"action":"allow","os":{"arch":"x86"}}]"#);
        // The `-Xss1M`/`-XX:-UseBASE64Intrinsics` bundle in real version JSONs gates on 32-bit x86: it must
        // apply to neither x86_64 nor aarch64.
        assert!(!allowed(&x86_args, &windows_env()));
        assert!(!allowed(&x86_args, &macos_env()));
        let mut x86 = windows_env();
        x86.arch = "x86";
        assert!(allowed(&x86_args, &x86));

        let arm64 = rules(r#"[{"action":"allow","os":{"arch":"aarch64"}}]"#);
        assert!(allowed(&arm64, &macos_env()));
        assert!(!allowed(&arm64, &windows_env()));
        let amd64 = rules(r#"[{"action":"allow","os":{"arch":"x86_64"}}]"#);
        assert!(allowed(&amd64, &windows_env()));
        assert!(!allowed(&amd64, &macos_env()));
    }

    #[test]
    fn feature_rules() {
        let r = rules(r#"[{"action":"allow","features":{"is_demo_user":true}}]"#);
        assert!(!allowed(&r, &windows_env()));
        let mut e = windows_env();
        e.features.insert("is_demo_user");
        assert!(allowed(&r, &e));
    }
}
