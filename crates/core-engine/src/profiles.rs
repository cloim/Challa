use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppRule {
    pub application: String,
    pub profile: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProfileSettings {
    pub active_profile: String,
    pub rules: Vec<AppRule>,
    /// Apps that receive snippets as key input instead of a clipboard paste.
    pub key_input_apps: Vec<String>,
    /// Accept keys injected by remote desktop hosts such as Parsec. Vault snippets stay physical-only.
    pub remote_input: bool,
}
impl Default for ProfileSettings {
    fn default() -> Self {
        Self {
            active_profile: "work".into(),
            rules: Vec::new(),
            key_input_apps: Vec::new(),
            remote_input: false,
        }
    }
}
fn valid_application(application: &str) -> bool {
    application.to_ascii_lowercase().ends_with(".exe")
        && application.len() > 4
        && application.len() <= 128
        && !application.contains(['/', '\\', '*', '?', ':'])
}
impl ProfileSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.active_profile.as_str(), "work" | "personal") || self.rules.len() > 100 {
            return Err("업무 또는 개인 프로필을 선택해 주세요".into());
        }
        let mut apps = std::collections::HashSet::new();
        for rule in &self.rules {
            if !matches!(rule.profile.as_str(), "work" | "personal")
                || !valid_application(&rule.application)
                || !apps.insert(rule.application.to_ascii_lowercase())
            {
                return Err("중복 없이 앱 실행 파일 이름과 프로필을 지정해 주세요".into());
            }
        }
        let mut key_apps = std::collections::HashSet::new();
        if self.key_input_apps.len() > 100
            || !self.key_input_apps.iter().all(|application| {
                valid_application(application) && key_apps.insert(application.to_ascii_lowercase())
            })
        {
            return Err("키 입력으로 치환할 앱의 실행 파일 이름을 중복 없이 입력해 주세요".into());
        }
        Ok(())
    }
    pub fn effective(&self, app: &str) -> &str {
        self.rules
            .iter()
            .find(|r| r.application.eq_ignore_ascii_case(app))
            .map(|r| r.profile.as_str())
            .unwrap_or(&self.active_profile)
    }
}
#[derive(Default)]
pub struct ProfileContext {
    active: AtomicU8,
    pid: AtomicU32,
    key_input_apps: RwLock<Vec<String>>,
    remote_input: AtomicBool,
}
impl ProfileContext {
    pub fn set_remote_input(&self, enabled: bool) {
        self.remote_input.store(enabled, Ordering::Release);
    }
    pub fn allows_remote_input(&self) -> bool {
        self.remote_input.load(Ordering::Acquire)
    }
    pub fn set_key_input_apps(&self, applications: &[String]) {
        if let Ok(mut apps) = self.key_input_apps.write() {
            *apps = applications
                .iter()
                .map(|a| a.to_ascii_lowercase())
                .collect();
        }
    }
    /// Clipboard paste is the default. Listed apps keep ordered key input.
    pub fn uses_key_input(&self, application: &str) -> bool {
        self.key_input_apps
            .read()
            .is_ok_and(|apps| apps.iter().any(|a| a.eq_ignore_ascii_case(application)))
    }
    pub fn set(&self, profile: &str) {
        self.active.store(
            match profile {
                "work" => 1,
                "personal" => 2,
                _ => 0,
            },
            Ordering::Release,
        );
    }
    pub fn get(&self) -> &'static str {
        match self.active.load(Ordering::Acquire) {
            1 => "work",
            2 => "personal",
            _ => "common",
        }
    }
    pub fn set_target(&self, pid: u32, profile: &str) {
        self.pid.store(0, Ordering::Release);
        self.set(profile);
        self.pid.store(pid, Ordering::Release);
    }
    pub fn for_process(&self, pid: u32) -> &'static str {
        if self.pid.load(Ordering::Acquire) != pid {
            return "common";
        }
        let profile = self.get();
        if self.pid.load(Ordering::Acquire) == pid {
            profile
        } else {
            "common"
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules_override_default_and_unknown_processes_get_common_only() {
        let settings = ProfileSettings {
            active_profile: "work".into(),
            rules: vec![AppRule {
                application: "mail.exe".into(),
                profile: "personal".into(),
            }],
            key_input_apps: vec!["Terminal.exe".into()],
            remote_input: true,
        };
        assert_eq!(settings.effective("MAIL.EXE"), "personal");
        assert_eq!(settings.effective("editor.exe"), "work");
        assert!(settings.validate().is_ok());
        let mut invalid = settings.clone();
        invalid.rules.push(invalid.rules[0].clone());
        assert!(invalid.validate().is_err());
        let mut invalid = settings.clone();
        invalid.key_input_apps.push("terminal.EXE".into());
        assert!(invalid.validate().is_err());
        invalid.key_input_apps = vec!["C:\\tools\\app.exe".into()];
        assert!(invalid.validate().is_err());
        let context = ProfileContext::default();
        context.set_key_input_apps(&settings.key_input_apps);
        assert!(context.uses_key_input("terminal.exe"));
        assert!(!context.uses_key_input("chrome.exe"));
        assert!(!context.allows_remote_input());
        context.set_remote_input(settings.remote_input);
        assert!(context.allows_remote_input());
        let legacy: ProfileSettings =
            serde_json::from_str(r#"{"active_profile":"work","rules":[]}"#).unwrap();
        assert!(!legacy.remote_input);
        context.set_target(10, "work");
        assert_eq!(context.for_process(10), "work");
        assert_eq!(context.for_process(11), "common");
    }
}
