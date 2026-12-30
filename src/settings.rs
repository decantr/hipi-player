use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenSwitch {
	StatusBar,
	HomeScreen,
}

impl ScreenSwitch {
	pub const ALL: [ScreenSwitch; 2] = [ScreenSwitch::StatusBar, ScreenSwitch::HomeScreen];

	fn fileName(self) -> &'static str {
		match self {
			ScreenSwitch::StatusBar => "status-bar",
			ScreenSwitch::HomeScreen => "home-screen",
		}
	}

	pub fn read(self, data_dir: &Path) -> bool {
		let is_on_at_first = self == ScreenSwitch::StatusBar;
		readSetting(data_dir, self.fileName()).map_or(is_on_at_first, |value| value == "on")
	}

	pub fn save(self, data_dir: &Path, is_on: bool) -> io::Result<()> {
		saveSetting(data_dir, self.fileName(), if is_on { "on" } else { "off" })
	}
}

pub fn readSetting(data_dir: &Path, name: &str) -> Option<String> {
	let value = fs::read_to_string(data_dir.join(name)).ok()?.trim().to_string();
	(!value.is_empty()).then_some(value)
}

// A power cut leaves either the old value or the new one, never half a file
pub fn saveSetting(data_dir: &Path, name: &str, value: &str) -> io::Result<()> {
	let new_path = data_dir.join(format!("{name}.new"));
	let mut file = File::create(&new_path)?;
	file.write_all(value.as_bytes())?;
	file.sync_all()?;
	fs::rename(new_path, data_dir.join(name))?;
	File::open(data_dir)?.sync_all()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn savesAndIgnoresEmptyFiles() {
		let folder = std::env::temp_dir().join(format!("hi-pi-settings-{}", std::process::id()));
		fs::create_dir_all(&folder).unwrap();
		assert_eq!(readSetting(&folder, "dac"), None);
		saveSetting(&folder, "dac", "Audio").unwrap();
		saveSetting(&folder, "dac", "PS100").unwrap();
		assert_eq!(readSetting(&folder, "dac").as_deref(), Some("PS100"));
		fs::write(folder.join("dac"), "").unwrap();
		assert_eq!(readSetting(&folder, "dac"), None);
		fs::remove_dir_all(&folder).unwrap();
	}
}
