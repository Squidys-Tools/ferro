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

/// What the rules are evaluated against.
#[derive(Debug, Clone)]
pub struct Env {
    pub os_version: (u32, u32, u32),
    pub features: HashSet<&'static str>,
}

impl Env {
    pub fn current() -> Self {
        Self { os_version: crate::win::os_version(), features: HashSet::new() }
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
        let name_ok = self.name.as_deref().is_none_or(|n| n == "windows");
        let arch_ok = self.arch.as_deref().is_none_or(|a| match a {
            "x86" => cfg!(target_arch = "x86"),
            "arm64" | "aarch64" => cfg!(target_arch = "aarch64"),
            "x86_64" | "amd64" => cfg!(target_arch = "x86_64"),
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

    fn env() -> Env {
        Env { os_version: (10, 0, 26100), features: HashSet::new() }
    }

    fn rules(json: &str) -> Vec<Rule> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn os_and_range_rules() {
        assert!(allowed(&[], &env()));
        assert!(allowed(&rules(r#"[{"action":"allow","os":{"name":"windows"}}]"#), &env()));
        assert!(!allowed(&rules(r#"[{"action":"allow","os":{"name":"osx"}}]"#), &env()));
        assert!(!allowed(&rules(r#"[{"action":"allow"},{"action":"disallow","os":{"name":"windows"}}]"#), &env()));
        assert!(allowed(&rules(r#"[{"action":"allow","os":{"name":"windows","versionRange":{"min":"10.0.17134"}}}]"#), &env()));
        assert!(!allowed(&rules(r#"[{"action":"allow","os":{"name":"windows","versionRange":{"max":"10.0.17134"}}}]"#), &env()));
        assert!(!allowed(&rules(r#"[{"action":"allow","os":{"arch":"x86"}}]"#), &env()));
    }

    #[test]
    fn feature_rules() {
        let r = rules(r#"[{"action":"allow","features":{"is_demo_user":true}}]"#);
        assert!(!allowed(&r, &env()));
        let mut e = env();
        e.features.insert("is_demo_user");
        assert!(allowed(&r, &e));
    }
}
