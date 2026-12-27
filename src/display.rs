use drm::control::connector::State;
use drm::control::Device as _;
use std::fs;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, RawFd};

const DPMS_ON: u64 = 0;
const DPMS_OFF: u64 = 3;

struct Screen(BorrowedFd<'static>);

impl AsFd for Screen {
	fn as_fd(&self) -> BorrowedFd<'_> {
		self.0
	}
}

impl drm::Device for Screen {}
impl drm::control::Device for Screen {}

pub fn setDisplayPower(is_on: bool) {
	let mut result = Err(io::Error::other("no open screen"));
	for screen in findScreens() {
		result = setPower(&screen, if is_on { DPMS_ON } else { DPMS_OFF });
		if result.is_ok() {
			break;
		}
	}
	if let Err(error) = result {
		eprintln!("!! could not change the display power: {error}");
	}
}

// Linux only lets the program that draws on the screen do this, so it must reuse the file that Slint opened
fn findScreens() -> Vec<Screen> {
	let Ok(entries) = fs::read_dir("/proc/self/fd") else {
		return Vec::new();
	};
	let mut numbers: Vec<RawFd> = entries
		.flatten()
		.filter(|entry| {
			fs::read_link(entry.path()).is_ok_and(|path| path.to_string_lossy().starts_with("/dev/dri/card"))
		})
		.filter_map(|entry| entry.file_name().to_str()?.parse().ok())
		.collect();
	numbers.sort_unstable();
	numbers
		.into_iter()
		// SAFETY: Slint keeps its screen files open until the app ends
		.map(|number| Screen(unsafe { BorrowedFd::borrow_raw(number) }))
		.collect()
}

fn setPower(screen: &Screen, power: u64) -> io::Result<()> {
	for connector in screen.resource_handles()?.connectors() {
		if screen.get_connector(*connector, false)?.state() != State::Connected {
			continue;
		}
		let properties = screen.get_properties(*connector)?.as_hashmap(screen)?;
		if let Some(property) = properties.get("DPMS") {
			screen.set_property(*connector, property.handle(), power)?;
		}
	}
	Ok(())
}
