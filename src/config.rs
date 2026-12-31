use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
	#[serde(default)]
	pub rotation: u16,
	#[serde(default = "defaultSleepMinutes")]
	pub sleep_minutes: u32,
	#[serde(default = "defaultBrightness")]
	pub brightness: u32,
	#[serde(default = "defaultDimBrightness")]
	pub dim_brightness: u32,
	#[serde(default = "defaultDataDir")]
	pub data_dir: PathBuf,
	#[serde(default)]
	pub airplay_name: String,
	pub web_port: Option<u16>,
	#[serde(default)]
	pub dacs: Vec<Dac>,
	pub sources: Vec<Source>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dac {
	pub id: String,
	pub name: Option<String>,
	pub level: Option<String>,
	#[serde(default)]
	pub has_pops: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
	pub name: String,
	pub path: PathBuf,
	#[serde(default)]
	pub is_network: bool,
}

fn defaultSleepMinutes() -> u32 {
	10
}

fn defaultBrightness() -> u32 {
	100
}

fn defaultDimBrightness() -> u32 {
	15
}

fn defaultDataDir() -> PathBuf {
	PathBuf::from("/var/lib/hi-pi")
}

pub fn loadConfig(path: &Path) -> Result<Config, String> {
	let text = fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
	let mut config = parseConfig(&text)?;
	fs::create_dir_all(&config.data_dir)
		.map_err(|error| format!("could not create {}: {error}", config.data_dir.display()))?;
	config.data_dir = absolute(&config.data_dir)?;
	for source in &mut config.sources {
		source.path = absolute(&source.path)?;
	}
	Ok(config)
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
	std::path::absolute(path).map_err(|error| format!("bad path {}: {error}", path.display()))
}

fn parseConfig(text: &str) -> Result<Config, String> {
	let config: Config = toml::from_str(text).map_err(|error| error.to_string())?;
	if ![0, 90, 180, 270].contains(&config.rotation) {
		return Err(format!("rotation must be 0, 90, 180 or 270, not {}", config.rotation));
	}
	for level in [config.brightness, config.dim_brightness] {
		if !(1..=100).contains(&level) {
			return Err(format!("brightness must be from 1 to 100, not {level}"));
		}
	}
	for dac in &config.dacs {
		if let Some(level) = dac.level.as_ref().filter(|level| !isLevel(level)) {
			return Err(format!(
				"level for {} must be like \"100%\" or \"0dB\", not \"{level}\"",
				dac.id
			));
		}
	}
	for (index, source) in config.sources.iter().enumerate() {
		if source.name.is_empty() || source.name.starts_with('.') || source.name.contains('/') {
			return Err(format!("bad source name \"{}\"", source.name));
		}
		if config.sources[..index].iter().any(|other| other.name == source.name) {
			return Err(format!("source name \"{}\" is used twice", source.name));
		}
	}
	Ok(config)
}

fn isLevel(level: &str) -> bool {
	level
		.strip_suffix('%')
		.or_else(|| level.strip_suffix("dB"))
		.is_some_and(|number| !number.is_empty() && number.chars().all(|digit| digit.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn readsExampleConfig() {
		let config = parseConfig(include_str!("../config.example.toml")).unwrap();
		let ids: Vec<_> = config.dacs.iter().map(|dac| dac.id.as_str()).collect();
		assert_eq!(ids, ["Audio", "PS100"]);
		assert_eq!(config.dacs[1].level.as_deref(), Some("100%"));
		assert_eq!(config.sources[0].path, Path::new("/mnt/music"));
		assert_eq!(config.airplay_name, "hi-pi");
		assert_eq!(config.web_port, Some(80));
	}

	#[test]
	fn rejectsBadValues() {
		let source = |name: &str| format!("[[sources]]\nname = \"{name}\"\npath = \"/a\"\n");
		assert!(parseConfig(&format!("rotation = 45\n{}", source("USB"))).is_err());
		for line in ["brightness = 0", "brightness = 101", "dim_brightness = 0"] {
			assert!(parseConfig(&format!("{line}\n{}", source("USB"))).is_err(), "{line}");
		}
		assert!(parseConfig(&source("a/b")).is_err());
		assert!(parseConfig(&source("..")).is_err());
		assert!(parseConfig(&(source("USB") + &source("USB"))).is_err());
		for level in ["100", "%", "-3dB", "loud"] {
			let text = format!("{}[[dacs]]\nid = \"PS100\"\nlevel = \"{level}\"\n", source("USB"));
			assert!(parseConfig(&text).is_err(), "{level}");
		}
		assert!(parseConfig(&format!("typo = 1\n{}", source("USB"))).is_err());
	}
}
