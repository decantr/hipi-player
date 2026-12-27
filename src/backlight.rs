use std::fs;
use std::path::Path;

pub fn setBacklight(folder: &Path, is_on: bool) {
	let Ok(entries) = fs::read_dir(folder) else { return };
	for screen in entries.flatten().map(|entry| entry.path()) {
		let level = if is_on {
			fs::read_to_string(screen.join("max_brightness"))
		} else {
			Ok("0".to_string())
		};
		if let Err(error) = level.and_then(|level| fs::write(screen.join("brightness"), level.trim())) {
			eprintln!("!! could not set the backlight: {error}");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn turnsScreensOffAndOn() {
		let folder = std::env::temp_dir().join(format!("hi-pi-backlight-{}", std::process::id()));
		let screen = folder.join("panel");
		fs::create_dir_all(&screen).unwrap();
		fs::write(screen.join("max_brightness"), "31\n").unwrap();
		setBacklight(&folder, false);
		assert_eq!(fs::read_to_string(screen.join("brightness")).unwrap(), "0");
		setBacklight(&folder, true);
		assert_eq!(fs::read_to_string(screen.join("brightness")).unwrap(), "31");
		fs::remove_dir_all(&folder).unwrap();
	}
}
