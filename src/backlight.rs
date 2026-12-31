use std::fs;
use std::io;
use std::path::Path;

pub fn setBacklight(folder: &Path, percent: u32) {
	let Ok(entries) = fs::read_dir(folder) else { return };
	for screen in entries.flatten().map(|entry| entry.path()) {
		let result = fs::read_to_string(screen.join("max_brightness")).and_then(|highest| {
			let highest: u32 = highest.trim().parse().map_err(io::Error::other)?;
			let level = (highest * percent).div_ceil(100);
			fs::write(screen.join("brightness"), level.to_string())
		});
		if let Err(error) = result {
			eprintln!("!! could not set the backlight: {error}");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn setsTheBrightness() {
		let folder = std::env::temp_dir().join(format!("hi-pi-backlight-{}", std::process::id()));
		let screen = folder.join("panel");
		fs::create_dir_all(&screen).unwrap();
		fs::write(screen.join("max_brightness"), "31\n").unwrap();
		for (percent, level) in [(0, "0"), (1, "1"), (15, "5"), (100, "31")] {
			setBacklight(&folder, percent);
			assert_eq!(fs::read_to_string(screen.join("brightness")).unwrap(), level);
		}
		fs::remove_dir_all(&folder).unwrap();
	}
}
