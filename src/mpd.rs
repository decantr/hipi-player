use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const CHUNK_SIZE: &str = "262144";
const MAX_COVER_SIZE: usize = 20 * 1024 * 1024;

#[derive(Debug)]
pub enum Error {
	Io(io::Error),
	Rejected(String),
}

impl fmt::Display for Error {
	fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
		match self {
			Error::Io(error) => write!(formatter, "{error}"),
			Error::Rejected(message) => write!(formatter, "{message}"),
		}
	}
}

impl From<io::Error> for Error {
	fn from(error: io::Error) -> Self {
		Error::Io(error)
	}
}

pub type Fields = Vec<(String, String)>;

pub fn getField<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
	fields
		.iter()
		.find(|(key, _)| key == name)
		.map(|(_, value)| value.as_str())
}

pub fn quote(text: &str) -> String {
	format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

pub struct Client {
	reader: BufReader<TcpStream>,
}

impl Client {
	pub fn connect(port: u16) -> Result<Self, Error> {
		let stream = TcpStream::connect(("127.0.0.1", port))?;
		stream.set_read_timeout(Some(Duration::from_secs(10)))?;
		stream.set_nodelay(true)?;
		let mut client = Client {
			reader: BufReader::new(stream),
		};
		let greeting = client.readLine()?;
		if !greeting.starts_with("OK MPD") {
			return Err(Error::Rejected(format!("unexpected greeting: {greeting}")));
		}
		client.run(&["binarylimit", CHUNK_SIZE])?;
		Ok(client)
	}

	fn readLine(&mut self) -> Result<String, Error> {
		let mut line = String::new();
		if self.reader.read_line(&mut line)? == 0 {
			return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
		}
		Ok(line.trim_end_matches('\n').to_string())
	}

	fn exchange(&mut self, arguments: &[&str]) -> Result<(Fields, Vec<u8>), Error> {
		let mut line = arguments[0].to_string();
		for argument in &arguments[1..] {
			line.push(' ');
			line.push_str(&quote(&argument.replace('\n', " ")));
		}
		line.push('\n');
		self.reader.get_mut().write_all(line.as_bytes())?;

		let mut fields = Fields::new();
		let mut data = Vec::new();
		loop {
			let line = self.readLine()?;
			if line == "OK" {
				return Ok((fields, data));
			}
			if line.starts_with("ACK ") {
				return Err(Error::Rejected(line));
			}
			let Some((key, value)) = line.split_once(": ") else {
				continue;
			};
			if key == "binary" {
				let size = value
					.parse()
					.map_err(|_| Error::Rejected(format!("bad binary size: {value}")))?;
				if size > MAX_COVER_SIZE {
					return Err(io::Error::from(io::ErrorKind::InvalidData).into());
				}
				data.resize(size, 0);
				self.reader.read_exact(&mut data)?;
				self.reader.read_exact(&mut [0])?;
			}
			fields.push((key.to_string(), value.to_string()));
		}
	}

	pub fn run(&mut self, arguments: &[&str]) -> Result<Fields, Error> {
		self.exchange(arguments).map(|(fields, _)| fields)
	}

	pub fn readCover(&mut self, file: &str) -> Result<Vec<u8>, Error> {
		let mut cover = Vec::new();
		loop {
			let (fields, chunk) = self.exchange(&["readpicture", file, &cover.len().to_string()])?;
			let size = getField(&fields, "size")
				.and_then(|size| size.parse().ok())
				.unwrap_or(0);
			cover.extend(&chunk);
			if chunk.is_empty() || cover.len() >= size || cover.len() > MAX_COVER_SIZE {
				return Ok(cover);
			}
		}
	}
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
	#[cfg_attr(target_os = "macos", allow(dead_code))]
	Alsa {
		card: String,
		has_pops: bool,
	},
	#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
	Mac,
	Silent,
}

pub struct Server {
	child: Child,
	pub client: Client,
	outputs: Vec<String>,
	library: PathBuf,
}

impl Server {
	pub fn start(data_dir: &Path, run_dir: &Path, port: u16, outputs: &[(String, Output)]) -> Result<Self, Error> {
		if TcpStream::connect(("127.0.0.1", port)).is_ok() {
			return Err(Error::Rejected(format!(
				"port {port} is already in use, stop the other MPD first"
			)));
		}
		let config_path = run_dir.join("mpd.conf");
		fs::write(&config_path, buildConfig(data_dir, run_dir, port, outputs))?;
		let mut child = Command::new("mpd")
			.args(["--no-daemon", "--stderr"])
			.arg(&config_path)
			.stdin(Stdio::null())
			.spawn()
			.map_err(|error| Error::Rejected(format!("could not start mpd: {error}")))?;
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			match Client::connect(port) {
				Ok(client) => {
					let outputs = outputs.iter().map(|(name, _)| name.clone()).collect();
					return Ok(Server {
						child,
						client,
						outputs,
						library: data_dir.join("mpd.db"),
					});
				}
				Err(error) => {
					if let Some(status) = child.try_wait()? {
						return Err(Error::Rejected(format!("mpd stopped: {status}")));
					}
					if Instant::now() > deadline {
						child.kill()?;
						child.wait()?;
						return Err(error);
					}
					thread::sleep(Duration::from_millis(50));
				}
			}
		}
	}

	pub fn hasOutput(&self, name: &str) -> bool {
		self.outputs.iter().any(|output| output == name)
	}

	// The new output is enabled first, because MPD stops when it has none
	pub fn useOutput(&mut self, name: &str) -> Result<(), Error> {
		let fields = self.client.run(&["outputs"])?;
		let ids = fields.iter().filter(|(key, _)| key == "outputid").map(|(_, id)| id);
		let names = fields
			.iter()
			.filter(|(key, _)| key == "outputname")
			.map(|(_, name)| name);
		let (chosen, others): (Vec<_>, Vec<_>) = ids.zip(names).partition(|(_, output)| *output == name);
		for (id, _) in chosen {
			self.client.run(&["enableoutput", id])?;
		}
		for (id, _) in others {
			self.client.run(&["disableoutput", id])?;
		}
		Ok(())
	}

	// The kill command lets MPD save the queue, which SIGKILL does not
	pub fn stop(mut self) {
		// MPD also saves an unfinished scan, which forgets songs
		let copy = self.library.with_extension("copy");
		let is_scanning = self
			.client
			.run(&["status"])
			.is_ok_and(|status| getField(&status, "updating_db").is_some());
		let has_copy = is_scanning && fs::copy(&self.library, &copy).is_ok();
		self.stopProcess();
		if has_copy {
			if let Err(error) = fs::rename(&copy, &self.library) {
				eprintln!("!! could not keep the library: {error}");
			}
		}
	}

	fn stopProcess(&mut self) {
		let _ = self.client.run(&["kill"]);
		for _ in 0..60 {
			if !matches!(self.child.try_wait(), Ok(None)) {
				return;
			}
			thread::sleep(Duration::from_millis(50));
		}
		let _ = self.child.kill();
		let _ = self.child.wait();
	}
}

pub fn musicDir(data_dir: &Path) -> PathBuf {
	data_dir.join("music")
}

pub fn stateFile(run_dir: &Path) -> PathBuf {
	run_dir.join("mpd.state")
}

fn buildConfig(data_dir: &Path, run_dir: &Path, port: u16, outputs: &[(String, Output)]) -> String {
	let path = |path: PathBuf| quote(&path.to_string_lossy());
	let mut text = format!(
		"music_directory {}\ndb_file {}\nstate_file {}\nbind_to_address \"127.0.0.1\"\nport \"{port}\"\nrestore_paused \"yes\"\nauto_update \"no\"\nzeroconf_enabled \"no\"\nreplaygain \"off\"\nresampler {{\n\tplugin \"soxr\"\n\tquality \"very high\"\n}}\n",
		path(musicDir(data_dir)),
		path(data_dir.join("mpd.db")),
		path(stateFile(run_dir)),
	);
	let silent = [("silent".to_string(), Output::Silent)];
	for (name, output) in if outputs.is_empty() { &silent } else { outputs } {
		text += &buildOutput(name, output);
	}
	text
}

fn buildOutput(name: &str, output: &Output) -> String {
	let lines = match output {
		Output::Alsa { card, has_pops } => {
			let device = quote(&format!("hw:{card}"));
			// The Fosi can pop when its sample rate changes between songs
			let format = if *has_pops { "\tformat \"44100:16:2\"\n" } else { "" };
			format!("\ttype \"alsa\"\n\tdevice {device}\n\tauto_resample \"no\"\n{format}")
		}
		Output::Mac => "\ttype \"osx\"\n".to_string(),
		Output::Silent => "\ttype \"null\"\n".to_string(),
	};
	format!(
		"audio_output {{\n\tname {}\n\tmixer_type \"none\"\n{lines}}}\n",
		quote(name)
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn quotesSpecialCharacters() {
		assert_eq!(quote(r#"a "b" \c"#), r#""a \"b\" \\c""#);
	}

	fn configFor(has_pops: bool) -> String {
		let card = "PS100".to_string();
		buildConfig(
			Path::new("/data"),
			Path::new("/run/hi-pi"),
			6600,
			&[(card.clone(), Output::Alsa { card, has_pops })],
		)
	}

	#[test]
	fn neverUsesVolumeControl() {
		let text = configFor(false);
		assert!(text.contains("device \"hw:PS100\""));
		assert!(text.contains("mixer_type \"none\""));
		assert!(text.contains("replaygain \"off\""));
	}

	#[test]
	fn fixesTheRateOnlyForDacsThatPop() {
		assert!(configFor(true).contains("format \"44100:16:2\""));
		assert!(!configFor(false).contains("format \""));
	}
}
