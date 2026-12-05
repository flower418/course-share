use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_download_dir")]
    pub download_dir: String,
    #[serde(default = "default_ffmpeg")]
    pub ffmpeg: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_auto_update")]
    pub auto_update: bool,
    /// Courses the user marked "不感兴趣"; hidden everywhere in the app.
    #[serde(default)]
    pub hidden_courses: Vec<HiddenCourse>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HiddenCourse {
    pub key: String,
    pub name: String,
}

fn default_download_dir() -> String {
    dirs::download_dir()
        .or_else(|| dirs::home_dir())
        .unwrap_or_else(|| PathBuf::from("."))
        .join("CourseShare")
        .to_string_lossy()
        .to_string()
}

fn default_ffmpeg() -> String {
    String::new()
}

fn default_theme() -> String {
    "auto".to_string()
}

fn default_auto_update() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            ffmpeg: default_ffmpeg(),
            theme: default_theme(),
            auto_update: default_auto_update(),
            hidden_courses: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn is_course_hidden(&self, key: &str, name: &str) -> bool {
        let name = name.trim();
        self.hidden_courses.iter().any(|hidden| {
            hidden.key == key || (!name.is_empty() && hidden.name.trim() == name)
        })
    }

    pub fn config_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("course-share")
    }

    pub fn data_dir() -> PathBuf {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("course-share")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    pub fn cookie_path() -> PathBuf {
        Self::data_dir().join("cookies.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let mut config = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .unwrap_or_default();
        if config.ffmpeg.trim() == "ffmpeg" || config.ffmpeg.trim() == "auto" {
            config.ffmpeg.clear();
        }
        config
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let data = serde_json::to_vec_pretty(self)?;
        fs::write(&path, data).with_context(|| format!("write {}", path.display()))?;
        Ok(())
    }

    pub fn download_path(&self) -> PathBuf {
        PathBuf::from(shellexpand_home(&self.download_dir))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

impl Credentials {
    pub fn path() -> PathBuf {
        AppConfig::data_dir().join("credentials.json")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let data = serde_json::to_vec_pretty(self)?;
        fs::write(&path, data).with_context(|| format!("write {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn clear() {
        let _ = fs::remove_file(Self::path());
    }
}

fn shellexpand_home(value: &str) -> String {
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().to_string();
        }
    }
    value.to_string()
}

#[cfg(test)]
mod hidden_course_tests {
    use super::*;

    #[test]
    fn hidden_course_matches_by_key_or_name() {
        let mut config = AppConfig::default();
        config.hidden_courses.push(HiddenCourse {
            key: "id:_107279_1".to_string(),
            name: "复变函数".to_string(),
        });
        // Same key, or the same course under a different id.
        assert!(config.is_course_hidden("id:_107279_1", ""));
        assert!(config.is_course_hidden("id:haoxue-209000", " 复变函数 "));
        assert!(!config.is_course_hidden("id:haoxue-1", "实变函数"));
        assert!(!config.is_course_hidden("id:other", ""));
    }

    #[test]
    fn old_config_with_starred_courses_still_loads() {
        let config: AppConfig =
            serde_json::from_str(r#"{"starred_courses":["id:x"],"theme":"dark"}"#).unwrap();
        assert_eq!(config.theme, "dark");
        assert!(config.hidden_courses.is_empty());
    }
}
