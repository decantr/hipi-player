use crate::mpd::{getField, quote, Client, Error};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const RELEASE_LIMIT: Duration = Duration::from_secs(2);
// Spotify adds this to the artist of a song that has a music video
const VIDEO_LABEL: &str = " • Video Available";
const PAUSED_LIMIT: Duration = Duration::from_secs(5 * 60);
// The remote control threads have other names, and a phone keeps those open without playing
const AUDIO_THREADS: [&str; 3] = ["ap2_ptp_", "ap2_ntp_", "rtsp_1_"];
const PAUSE_ARGUMENT: &str = "--pause-music";

struct Item {
	code: String,
	data: Vec<u8>,
}

#[derive(Default)]
pub struct Session {
	paused_at: Option<Instant>,
	pub is_playing: bool,
	pub title: String,
	pub artist: String,
	pub album: String,
	pub cover: Vec<u8>,
	pub duration: f64,
	has_new_cover: bool,
	client: Vec<u8>,
	position: f64,
	measured_at: Option<Instant>,
}

impl Session {
	pub fn isShown(&self) -> bool {
		self.is_playing
			|| self
				.paused_at
				.is_some_and(|paused_at| paused_at.elapsed() < PAUSED_LIMIT)
	}

	pub fn elapsed(&self) -> f64 {
		let running = match self.measured_at {
			Some(measured_at) if self.is_playing => measured_at.elapsed().as_secs_f64(),
			_ => 0.0,
		};
		(self.position + running).min(self.duration)
	}

	fn setPosition(&mut self, position: f64) {
		self.position = position;
		self.measured_at = Some(Instant::now());
	}

	fn setPlaying(&mut self, is_playing: bool) {
		self.setPosition(self.elapsed());
		if self.is_playing && !is_playing {
			self.paused_at = Some(Instant::now());
		}
		self.is_playing = is_playing;
	}

	fn end(&mut self) {
		self.setPlaying(false);
		self.paused_at = None;
	}

	fn setCover(&mut self, cover: Vec<u8>) {
		if cover != self.cover {
			self.cover = cover;
			self.has_new_cover = true;
		}
	}

	// A paused sender leaves the active state and does not send the song again when it resumes
	fn apply(&mut self, item: Item) {
		let text = || String::from_utf8_lossy(&item.data).trim().to_string();
		match item.code.as_str() {
			"abeg" | "pbeg" | "prsm" => self.setPlaying(true),
			"paus" | "pend" | "aend" => self.setPlaying(false),
			"clip" if item.data != self.client => {
				self.client = item.data;
				self.title.clear();
				self.artist.clear();
				self.album.clear();
				self.duration = 0.0;
				self.setCover(Vec::new());
			}
			"minm" => {
				let title = text();
				if title != self.title {
					self.title = title;
					self.setPosition(0.0);
				}
			}
			"asal" => self.album = text(),
			"asar" => self.artist = text().trim_end_matches(VIDEO_LABEL).to_string(),
			"astm" => {
				if let Ok(bytes) = item.data.try_into() {
					self.duration = f64::from(u32::from_be_bytes(bytes)) / 1000.0;
				}
			}
			"PICT" => self.setCover(item.data),
			"copl" => {
				if let Some(position) = readPosition(&item.data) {
					self.setPosition(position);
				}
			}
			_ => {}
		}
	}
}

pub struct AirPlay {
	child: Child,
	pub card_id: String,
	items: Receiver<Item>,
	pub session: Session,
}

impl AirPlay {
	pub fn start(program: &Path, run_dir: &Path, name: &str, card_id: &str) -> io::Result<Self> {
		let config_path = run_dir.join("airplay.conf");
		let pause_command = format!("{} {PAUSE_ARGUMENT}", std::env::current_exe()?.display());
		fs::write(&config_path, buildConfig(name, card_id, &pause_command))?;
		let mut child = Command::new(program)
			.arg("-c")
			.arg(&config_path)
			.stdin(Stdio::null())
			.stdout(Stdio::piped())
			.spawn()?;
		let output = child.stdout.take().expect("stdout is piped above");
		let (sender, items) = channel();
		thread::spawn(move || readItems(output, &sender));
		Ok(AirPlay {
			child,
			card_id: card_id.to_string(),
			items,
			session: Session::default(),
		})
	}

	pub fn hasStopped(&mut self) -> bool {
		!matches!(self.child.try_wait(), Ok(None))
	}

	pub fn update(&mut self) {
		while let Ok(item) = self.items.try_recv() {
			self.session.apply(item);
		}
	}

	pub fn isConnected(&self) -> bool {
		let Ok(threads) = fs::read_dir(format!("/proc/{}/task", self.child.id())) else {
			return false;
		};
		threads
			.flatten()
			.any(|thread| fs::read_to_string(thread.path().join("comm")).is_ok_and(|name| isAudioThread(&name)))
	}

	// A receiver that restarts often disappears from the AirPlay list of a phone
	pub fn dropSession(&mut self, asound: &Path) -> bool {
		let is_dropped = Command::new("busctl")
			.args(["--user", "--timeout=2", "call", "org.gnome.ShairportSync"])
			.args(["/org/gnome/ShairportSync", "org.gnome.ShairportSync", "DropSession"])
			.stdout(Stdio::null())
			.status()
			.is_ok_and(|status| status.success());
		if !is_dropped || !waitForRelease(asound) {
			return false;
		}
		self.update();
		self.session.end();
		true
	}

	pub fn takeNewCover(&mut self) -> bool {
		std::mem::take(&mut self.session.has_new_cover)
	}
}

// Asking it to stop lets the sender know, which SIGKILL does not
impl Drop for AirPlay {
	fn drop(&mut self) {
		if self.hasStopped() {
			return;
		}
		let _ = Command::new("kill").arg(self.child.id().to_string()).status();
		let deadline = Instant::now() + RELEASE_LIMIT;
		while Instant::now() < deadline {
			if self.hasStopped() {
				return;
			}
			thread::sleep(Duration::from_millis(50));
		}
		let _ = self.child.kill();
		let _ = self.child.wait();
	}
}

pub fn isPauseCommand(argument: Option<&str>) -> bool {
	argument == Some(PAUSE_ARGUMENT)
}

// Shairport Sync runs this before it plays, and waits for it, because only one program can use a DAC
pub fn pauseMusic(port: u16, asound: &Path) {
	match pauseMpd(port) {
		Ok(true) => {
			waitForRelease(asound);
		}
		Ok(false) => {}
		Err(error) => eprintln!("!! could not pause the music for AirPlay: {error}"),
	}
}

fn pauseMpd(port: u16) -> Result<bool, Error> {
	let mut client = Client::connect(port)?;
	let is_playing = getField(&client.run(&["status"])?, "state") == Some("play");
	client.run(&["pause", "1"])?;
	Ok(is_playing)
}

fn waitForRelease(asound: &Path) -> bool {
	let deadline = Instant::now() + RELEASE_LIMIT;
	while isInUse(asound) {
		if Instant::now() > deadline {
			return false;
		}
		thread::sleep(Duration::from_millis(50));
	}
	true
}

fn isAudioThread(name: &str) -> bool {
	AUDIO_THREADS.iter().any(|audio_thread| name.starts_with(audio_thread))
}

fn isInUse(asound: &Path) -> bool {
	let Ok(cards) = fs::read_dir(asound) else { return false };
	cards.flatten().any(|card| {
		fs::read_to_string(card.path().join("pcm0p/sub0/status")).is_ok_and(|status| status.trim() != "closed")
	})
}

fn buildConfig(name: &str, card_id: &str, pause_command: &str) -> String {
	format!(
		"general = {{\n\tname = {};\n\toutput_backend = \"alsa\";\n\tignore_volume_control = \"yes\";\n\tdbus_service_bus = \"session\";\n\tmpris_service_bus = \"session\";\n}};\n\nsessioncontrol = {{\n\trun_this_before_entering_active_state = {};\n\trun_this_before_play_begins = {};\n\twait_for_completion = \"yes\";\n}};\n\nalsa = {{\n\toutput_device = {};\n}};\n\nmetadata = {{\n\tenabled = \"yes\";\n\tinclude_cover_art = \"yes\";\n\tcover_art_cache_directory = \"\";\n\tpipe_name = \"/dev/stdout\";\n}};\n",
		quote(name),
		quote(pause_command),
		quote(pause_command),
		quote(&format!("hw:{card_id}")),
	)
}

fn readItems(output: impl Read, sender: &Sender<Item>) {
	let mut reader = BufReader::new(output);
	let mut text = Vec::new();
	while reader.read_until(b'>', &mut text).is_ok_and(|size| size > 0) {
		if !text.ends_with(b"</item>") {
			continue;
		}
		let item = parseItem(&String::from_utf8_lossy(&text));
		text.clear();
		if item.is_some_and(|item| sender.send(item).is_err()) {
			return;
		}
	}
}

fn parseItem(text: &str) -> Option<Item> {
	let code = u32::from_str_radix(findBetween(text, "<code>", "</code>")?, 16).ok()?;
	let data = findBetween(text, "<data encoding=\"base64\">", "</data>").map_or(Vec::new(), decodeBase64);
	Some(Item {
		code: String::from_utf8_lossy(&code.to_be_bytes()).into_owned(),
		data,
	})
}

fn findBetween<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
	text.split_once(start)?.1.split_once(end).map(|(inner, _)| inner)
}

fn decodeBase64(text: &str) -> Vec<u8> {
	let mut data = Vec::with_capacity(text.len() * 3 / 4);
	let (mut bits, mut bit_count) = (0u32, 0);
	for letter in text.bytes() {
		let value = match letter {
			b'A'..=b'Z' => letter - b'A',
			b'a'..=b'z' => letter - b'a' + 26,
			b'0'..=b'9' => letter - b'0' + 52,
			b'+' => 62,
			b'/' => 63,
			_ => continue,
		};
		bits = bits << 6 | u32::from(value);
		bit_count += 6;
		if bit_count >= 8 {
			bit_count -= 8;
			data.push((bits >> bit_count) as u8);
		}
	}
	data
}

fn readPosition(data: &[u8]) -> Option<f64> {
	let message = plist::Value::from_reader(io::Cursor::new(data)).ok()?;
	let info = message
		.as_dictionary()?
		.get("params")?
		.as_dictionary()?
		.get("params")?
		.as_dictionary()?;
	let get = |name: &str| info.get(&format!("kMRMediaRemoteNowPlayingInfo{name}"));
	let elapsed = get("ElapsedTime")?.as_real()?;
	let rate = get("PlaybackRate").and_then(plist::Value::as_real).unwrap_or(0.0);
	let measured_at: SystemTime = get("Timestamp")?.as_date()?.into();
	// The clocks can differ, so an impossible age counts as none
	let age = measured_at.elapsed().map_or(0.0, |age| age.as_secs_f64());
	let duration = get("Duration").and_then(plist::Value::as_real).unwrap_or(0.0);
	let position = elapsed + age * rate;
	Some(if position <= duration { position } else { elapsed })
}

#[cfg(test)]
mod tests {
	use super::*;

	fn item(code: &str, data: &[u8]) -> Item {
		Item {
			code: code.into(),
			data: data.into(),
		}
	}

	#[test]
	fn readsItemsFromTheStream() {
		let text = "<item><type>636f7265</type><code>6d696e6d</code><length>5</length>\n<data encoding=\"base64\">\nw5ZzdGVy</data></item>\n<item><type>73736e63</type><code>70626567</code><length>0</length></item>\n";
		let (sender, items) = channel();
		readItems(text.as_bytes(), &sender);
		drop(sender);
		let items: Vec<_> = items.iter().map(|item| (item.code, item.data)).collect();
		assert_eq!(
			items,
			[("minm".into(), "Öster".into()), ("pbeg".to_string(), Vec::new())]
		);
	}

	#[test]
	fn keepsTheSongWhilePausedAndDropsItForAnotherSender() {
		let mut session = Session::default();
		for (code, data) in [
			("clip", &b"10.0.0.2"[..]),
			("abeg", b""),
			("minm", b"Song"),
			("astm", &[0, 0, 0x27, 0x10]),
			("PICT", b"jpeg"),
			("paus", b""),
			("aend", b""),
		] {
			session.apply(item(code, data));
		}
		assert!(session.isShown() && !session.is_playing);
		session.paused_at = Instant::now().checked_sub(PAUSED_LIMIT);
		assert!(!session.isShown());
		assert_eq!((session.title.as_str(), session.duration), ("Song", 10.0));
		session.apply(item("clip", b"10.0.0.2"));
		session.apply(item("abeg", b""));
		assert!(session.isShown() && session.is_playing && session.title == "Song");
		session.end();
		session.apply(item("pend", b""));
		assert!(!session.isShown(), "a dropped session should not come back by itself");
		session.apply(item("clip", b"10.0.0.3"));
		assert!(session.title.is_empty() && session.cover.is_empty() && session.has_new_cover);
	}

	#[test]
	fn removesTheVideoLabelFromTheArtist() {
		let mut session = Session::default();
		for artist in ["Foreigner • Video Available", "Foreigner"] {
			session.apply(item("asar", artist.as_bytes()));
			assert_eq!(session.artist, "Foreigner");
			session.apply(item("asal", b"4"));
			assert_eq!(session.album, "4");
		}
	}

	#[test]
	fn countsOnlyAudioConnections() {
		assert!(isAudioThread("ap2_ptp_3\n"));
		assert!(!isAudioThread("ap2_rc_2\n") && !isAudioThread("listener\n"));
	}

	#[test]
	fn readsThePositionFromNowPlayingInfo() {
		let build = |elapsed: f64, age: u64| {
			let mut info = plist::Dictionary::new();
			let mut set = |name: &str, value: plist::Value| {
				info.insert(format!("kMRMediaRemoteNowPlayingInfo{name}"), value);
			};
			set("ElapsedTime", elapsed.into());
			set("Duration", 100.0.into());
			set("PlaybackRate", 1.0.into());
			let timestamp = SystemTime::now() - Duration::from_secs(age);
			set("Timestamp", plist::Value::Date(timestamp.into()));
			let mut message = plist::Dictionary::new();
			let mut params = plist::Dictionary::new();
			params.insert("params".into(), info.into());
			message.insert("params".into(), params.into());
			let mut data = Vec::new();
			plist::Value::from(message).to_writer_binary(&mut data).unwrap();
			readPosition(&data).unwrap()
		};
		assert!((build(30.0, 20) - 50.0).abs() < 1.0);
		assert!(
			(build(30.0, 3600) - 30.0).abs() < 1.0,
			"a wrong clock should be ignored"
		);
		assert!(readPosition(b"not a plist").is_none());
	}
}
