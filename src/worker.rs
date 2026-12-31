use crate::airplay::AirPlay;
use crate::config::{Config, Dac, Source};
use crate::dac::{chooseCard, listCards, setLevel, Card, Fader, DEFAULT_LEVEL};
use crate::mpd::{getField, musicDir, quote, stateFile, Error, Fields, Output, Server};
use crate::playlists::{
	cleanName, deletePlaylist, loadPlaylists, renamePlaylist, savePlaylist, sortPlaylists, Playlist, SavedSong,
	FAVOURITES,
};
use crate::search::{Index, Query};
use crate::settings::{readSetting, saveSetting, ScreenSwitch};
use crate::sources::{linkSources, listAvailable};
use crate::tailscale;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(500);
const TICKS_PER_CHECK: u32 = 4;
// Opening a song on a network share takes up to a second, so quick skips stay silent and open only the last one
const SKIP_DELAY: Duration = Duration::from_millis(200);
const FETCH_SIZE: usize = 256 * 1024;
const START_LIMIT: Duration = Duration::from_millis(200);
const TAILSCALE_SOCKET: &str = "/run/tailscale/tailscaled.sock";
// Plugging in a USB device can make the Pi drop the music drive for a few seconds
const DROPOUT_LIMIT: Duration = Duration::from_secs(8);
// The share connects a few seconds after the player starts, and that is no reason for a notice
const NETWORK_GRACE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
const NETWORK_NOTICE_TIME: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 60 });
// Nothing tells the Pi when songs change on another computer
const NETWORK_SCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_RESUME_TRIES: u32 = 10;
const UPCOMING_LIMIT: usize = 50;
const SEARCH_LIMIT: usize = 50;
const INDEX_STEP: usize = if cfg!(test) { 2 } else { 1000 };
const AIRPLAY_RETRY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Selection {
	All,
	Favourites,
	Unsorted,
	Genre(String),
	Artist(String),
	Album { title: String, artist: String },
	Playlist(String),
}

impl Selection {
	pub fn title(&self) -> &str {
		match self {
			Selection::All => "All Music",
			Selection::Favourites => FAVOURITES,
			Selection::Unsorted => "Unsorted",
			Selection::Artist(name) if name.is_empty() => "Unknown Artist",
			Selection::Genre(name) | Selection::Artist(name) | Selection::Playlist(name) => name,
			Selection::Album { title, .. } => title,
		}
	}
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistGroup {
	pub name: String,
	pub song_count: u32,
	pub songs: Vec<ListedSong>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ListedSong {
	pub file: String,
	pub title: String,
	pub artist: String,
	pub seconds: u32,
	pub is_available: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Group {
	pub selection: Selection,
	pub song_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpcomingSong {
	pub id: String,
	pub file: String,
	pub title: String,
	pub artist: String,
	pub seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FoundSong {
	pub file: String,
	pub title: String,
	pub artist: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FoundSongs {
	pub songs: Vec<FoundSong>,
	pub has_more: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum SongSource {
	#[default]
	None,
	Drive,
	Network,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Playing {
	pub file: String,
	pub title: String,
	pub artist: String,
	pub album: String,
	pub source: SongSource,
	pub selection: Option<Selection>,
	pub is_airplay: bool,
	pub is_favourite: bool,
	pub is_playing: bool,
	pub elapsed: u32,
	pub duration: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
	pub clock: String,
	pub uptime: String,
	pub dac: String,
	pub sources: Vec<SourceStatus>,
	pub has_network: bool,
	pub has_airplay: bool,
	pub has_tailscale: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SourceStatus {
	pub is_network: bool,
	pub is_available: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum PlaylistChange {
	Create { file: Option<String> },
	Add { file: String },
	Remove { file: String },
	Restore { file: String },
	Move { file: String, position: usize },
	Rename { new_name: String },
	Delete,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum QueueChange {
	Move { id: String, after: Option<String> },
	Remove { id: String },
	Restore { id: String },
}

struct QueuedSong {
	id: String,
	file: String,
	after: Option<String>,
}

enum Order<'a> {
	Shuffled,
	ShuffledAfter(&'a str),
	Listed(Option<&'a str>),
}

pub enum Request {
	Play(Selection),
	PlaySong(String),
	PlayFile(String),
	PlayInOrder {
		selection: Selection,
		file: Option<String>,
	},
	Search {
		text: String,
		allows_typos: bool,
		reply: Sender<FoundSongs>,
	},
	ChangePlaylist {
		name: String,
		change: PlaylistChange,
		reply: Sender<Result<String, String>>,
	},
	ChangeQueue {
		change: QueueChange,
		reply: Sender<Result<String, String>>,
	},
	TogglePlay,
	ToggleFavourite,
	Next,
	Previous,
	StopAirPlay,
	PickDac(String),
	SetScreenSwitch(ScreenSwitch, bool),
	Rescan,
	Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Update {
	Genres(Vec<Group>),
	Artists(Vec<Group>),
	Albums(Vec<Selection>),
	Playlists(Vec<PlaylistGroup>),
	Playing(Playing),
	Upcoming(Vec<UpcomingSong>),
	Cover(Vec<u8>),
	Dacs { cards: Vec<Card>, current: Option<String> },
	Switching(Option<String>),
	Scanning(bool),
	ScreenSwitch(ScreenSwitch, bool),
	Notice(String),
	Status(Status),
}

#[derive(PartialEq)]
struct Library {
	genres: Vec<Group>,
	artists: Vec<Group>,
	albums: Vec<Selection>,
}

pub struct Worker<P: Fn(Update)> {
	config: Config,
	run_dir: PathBuf,
	asound: PathBuf,
	port: u16,
	outputFor: fn(&Card) -> Output,
	publish: P,
	server: Option<Server>,
	cards: Vec<Card>,
	current: Option<Card>,
	picked: Option<String>,
	available: Vec<String>,
	selection: Option<Selection>,
	playing: Playing,
	queue_place: Option<(String, usize)>,
	notice: String,
	status: Option<Status>,
	is_updating: bool,
	last_scan: Instant,
	library: Option<Library>,
	song_index: Option<Index<FoundSong>>,
	playlists: Vec<Playlist>,
	last_removed: Option<(String, usize, SavedSong)>,
	last_unqueued: Option<QueuedSong>,
	needs_cover: bool,
	queue_position: Option<(usize, usize)>,
	skip_to: Option<usize>,
	skipped_at: Instant,
	fader: Option<Fader>,
	fetcher: Sender<PathBuf>,
	lost_since: Option<Instant>,
	network_lost_since: Option<Instant>,
	resume_point: Option<(String, u32)>,
	resume_tries: u32,
	airplay: Option<AirPlay>,
	airplay_program: PathBuf,
	airplay_started: Option<Instant>,
	shown: Playing,
}

impl<P: Fn(Update)> Worker<P> {
	pub fn new(config: Config, asound: PathBuf, port: u16, outputFor: fn(&Card) -> Output, publish: P) -> Self {
		let picked = readSetting(&config.data_dir, "dac");
		let playlists = loadPlaylists(&playlistDir(&config.data_dir));
		// systemd gives a folder in memory, so playing music never writes to the SD card
		let run_dir = std::env::var_os("RUNTIME_DIRECTORY").map_or(config.data_dir.clone(), PathBuf::from);
		Worker {
			config,
			run_dir,
			asound,
			port,
			outputFor,
			publish,
			server: None,
			cards: Vec::new(),
			current: None,
			picked,
			available: Vec::new(),
			selection: None,
			playing: Playing::default(),
			queue_place: None,
			notice: String::new(),
			status: None,
			is_updating: false,
			last_scan: Instant::now(),
			library: None,
			song_index: None,
			playlists,
			last_removed: None,
			last_unqueued: None,
			needs_cover: false,
			queue_position: None,
			skip_to: None,
			skipped_at: Instant::now(),
			fader: None,
			fetcher: startFetcher(),
			lost_since: None,
			network_lost_since: None,
			resume_point: None,
			resume_tries: 0,
			airplay: None,
			airplay_program: "shairport-sync".into(),
			airplay_started: None,
			shown: Playing::default(),
		}
	}

	pub fn run(mut self, requests: Receiver<Request>) {
		// The player must start silent, so the queue from before a power cut is dropped
		let _ = fs::remove_file(stateFile(&self.run_dir));
		for switch in ScreenSwitch::ALL {
			(self.publish)(Update::ScreenSwitch(switch, switch.read(&self.config.data_dir)));
		}
		let mut tick = 0;
		loop {
			if tick % TICKS_PER_CHECK == 0 {
				self.checkHardware();
				self.publishStatus();
			}
			tick = tick.wrapping_add(1);
			self.updateAirPlay();
			let is_skipping = self.skip_to.is_some();
			if !is_skipping {
				let result = self.refresh();
				self.report(result);
			}
			let wait = if is_skipping {
				SKIP_DELAY.saturating_sub(self.skipped_at.elapsed())
			} else if self.needs_cover {
				SKIP_DELAY
			} else {
				TICK
			};
			let mut next = requests.recv_timeout(wait);
			// A cover from a network share takes up to half a second, and would hold up the next tap
			if matches!(next, Err(RecvTimeoutError::Timeout)) {
				let result = if is_skipping {
					self.finishSkip()
				} else if self.needs_cover {
					self.loadCover()
				} else {
					Ok(())
				};
				self.report(result);
			}
			while let Ok(request) = next {
				if matches!(request, Request::Quit) {
					self.stopServer();
					return;
				}
				let result = self.handle(request);
				self.report(result);
				next = requests.recv_timeout(Duration::ZERO);
			}
			if matches!(next, Err(RecvTimeoutError::Disconnected)) {
				break;
			}
		}
		self.stopServer();
	}

	fn report(&mut self, result: Result<(), Error>) {
		let Err(error) = result else { return };
		if matches!(error, Error::Io(_)) {
			self.stopServer();
		}
		let message = error.to_string();
		if message != self.notice {
			eprintln!("!! {message}");
		}
		if self.server.is_none() {
			self.showNotice(message);
		}
	}

	fn showNotice(&mut self, notice: String) {
		if notice != self.notice {
			self.notice = notice.clone();
			(self.publish)(Update::Notice(notice));
		}
	}

	fn send(&mut self, arguments: &[&str]) -> Result<Fields, Error> {
		if self.server.is_none() {
			let outputs: Vec<_> = self
				.cards
				.iter()
				.map(|card| (card.id.clone(), (self.outputFor)(card)))
				.collect();
			let mut server = Server::start(&self.config.data_dir, &self.run_dir, self.port, &outputs)?;
			if let Some(card) = &self.current {
				server.useOutput(&card.id)?;
			}
			self.server = Some(server);
			self.startUpdate()?;
		}
		let server = self.server.as_mut().expect("server was started above");
		server.client.run(arguments)
	}

	fn stopServer(&mut self) {
		if let Some(server) = self.server.take() {
			server.stop();
		}
	}

	fn startUpdate(&mut self) -> Result<(), Error> {
		(self.publish)(Update::Scanning(true));
		// Scanning everything at once would forget the songs of a source that is missing for a moment
		let mut names = self.available.clone();
		let folders = self.send(&["lsinfo", "/"])?;
		names.extend(
			folders
				.iter()
				.filter(|(key, name)| {
					key == "directory" && self.config.sources.iter().all(|source| source.name != *name)
				})
				.map(|(_, name)| name.clone()),
		);
		self.scan(&names)?;
		if names.is_empty() {
			(self.publish)(Update::Scanning(false));
		}
		Ok(())
	}

	fn scan(&mut self, names: &[String]) -> Result<(), Error> {
		self.last_scan = Instant::now();
		for name in names {
			self.is_updating = true;
			self.send(&["update", name])?;
		}
		Ok(())
	}

	fn scanNetwork(&mut self) -> Result<(), Error> {
		if self.is_updating || self.last_scan.elapsed() < NETWORK_SCAN_INTERVAL {
			return Ok(());
		}
		let sources = self.config.sources.iter();
		let names: Vec<_> = sources
			.filter(|source| source.is_network && self.available.contains(&source.name))
			.map(|source| source.name.clone())
			.collect();
		self.scan(&names)
	}

	// Leaves out the songs of missing sources
	fn availableFilter(&self, filter: Option<String>) -> Option<String> {
		let missing = self
			.config
			.sources
			.iter()
			.filter(|source| !self.available.contains(&source.name));
		let filters: Vec<_> = filter
			.into_iter()
			.chain(missing.map(|source| format!("(!(base {}))", quote(&source.name))))
			.collect();
		match filters.as_slice() {
			[] => None,
			[filter] => Some(filter.clone()),
			filters => Some(format!("({})", filters.join(" AND "))),
		}
	}

	fn dropLostSongs(&mut self, lost: &[String]) -> Result<(), Error> {
		for name in lost {
			let songs = self.send(&["playlistfind", &format!("(base {})", quote(name))])?;
			let current = self.playing.file.clone();
			for song in songs.chunk_by(|_, (key, _)| key != "file") {
				// MPD can play on from memory, and goes to the next song by itself
				if getField(song, "file") == Some(&current) {
					continue;
				}
				if let Some(id) = getField(song, "Id") {
					self.send(&["deleteid", id])?;
				}
			}
		}
		Ok(())
	}

	fn findSource(&self, file: &str) -> SongSource {
		let source = self.config.sources.iter().find(|source| isInSource(file, &source.name));
		match source {
			Some(source) if source.is_network => SongSource::Network,
			Some(_) => SongSource::Drive,
			None => SongSource::None,
		}
	}

	fn isDrive(&self, name: &str) -> bool {
		self.config
			.sources
			.iter()
			.any(|source| source.name == name && !source.is_network)
	}

	fn checkHardware(&mut self) {
		// MPD must know the DACs when it starts, and the first scan below starts it
		let cards = self.listNamedCards();
		if cards != self.cards {
			self.cards = cards;
			self.publishDacs();
		}
		let is_connected = self
			.current
			.as_ref()
			.is_some_and(|current| self.cards.contains(current));
		if !(is_connected && self.shown.is_playing) {
			let preferred: Vec<_> = self.config.dacs.iter().map(|dac| dac.id.clone()).collect();
			let chosen = chooseCard(&self.cards, self.picked.as_deref(), &preferred).cloned();
			self.useCard(chosen, false);
		}
		self.prepareNewCards();

		let available = listAvailable(&self.config.sources);
		let lost: Vec<_> = self
			.available
			.iter()
			.filter(|name| !available.contains(name))
			.cloned()
			.collect();
		let has_lost_drive = lost.iter().any(|name| self.isDrive(name));
		let is_dropout = has_lost_drive && self.lost_since.get_or_insert_with(Instant::now).elapsed() < DROPOUT_LIMIT;
		if !is_dropout && (available != self.available || self.server.is_none()) {
			if let Err(error) = linkSources(&musicDir(&self.config.data_dir), &self.config.sources, &available) {
				eprintln!("!! could not link the sources: {error}");
				return;
			}
			let had_server = self.server.is_some();
			self.available = available;
			let mut result = Ok(());
			if lost
				.iter()
				.any(|name| self.isDrive(name) && isInSource(&self.playing.file, name))
			{
				self.selection = None;
				self.resume_point = None;
				result = self.send(&["clear"]).map(|_| ());
			}
			let result = result
				.and_then(|_| self.dropLostSongs(&lost))
				.and_then(|_| self.loadLibrary())
				// Starting MPD has already started a scan
				.and_then(|_| if had_server { self.startUpdate() } else { Ok(()) });
			self.report(result);
		}
		if !is_dropout {
			self.lost_since = None;
		}
		// music-sync leaves this file after it has copied songs
		if fs::remove_file(self.run_dir.join("rescan")).is_ok() {
			let result = self.startUpdate();
			self.report(result);
		}
		let result = self.scanNetwork();
		self.report(result);
	}

	// MPD only learns about a new DAC when it starts, so do that before someone picks it
	fn prepareNewCards(&mut self) {
		let has_new_card = self
			.server
			.as_ref()
			.is_some_and(|server| self.cards.iter().any(|card| !server.hasOutput(&card.id)));
		if has_new_card && !self.playing.is_playing {
			self.stopServer();
		}
	}

	fn listNamedCards(&self) -> Vec<Card> {
		let mut cards = listCards(&self.asound);
		cards.retain(|card| card.is_usb || self.findDac(&card.id).is_some());
		for card in &mut cards {
			let Some(dac) = self.findDac(&card.id) else { continue };
			card.has_pops = dac.has_pops;
			if let Some(name) = &dac.name {
				card.name = name.clone();
			}
		}
		cards
	}

	fn findDac(&self, id: &str) -> Option<&Dac> {
		self.config.dacs.iter().find(|dac| dac.id == id)
	}

	fn useCard(&mut self, card: Option<Card>, resume: bool) {
		if card == self.current {
			return;
		}
		(self.publish)(Update::Switching(card.as_ref().map(|card| card.id.clone())));
		self.current = card;
		self.setVolume();
		let result = self.moveOutput(resume);
		self.report(result);
		self.publishDacs();
		(self.publish)(Update::Switching(None));
	}

	fn moveOutput(&mut self, resume: bool) -> Result<(), Error> {
		if self.server.is_some() && !resume {
			self.send(&["pause", "1"])?;
			self.send(&["clearerror"])?;
		}
		let Some(id) = self.current.as_ref().map(|card| card.id.clone()) else {
			return Ok(());
		};
		match self.server.as_mut() {
			Some(server) if server.hasOutput(&id) => server.useOutput(&id)?,
			_ => self.stopServer(),
		}
		if resume {
			self.send(&["pause", "0"])?;
		}
		Ok(())
	}

	fn setVolume(&mut self) {
		self.fader = None;
		if let Some(Output::Alsa { card, has_pops }) = self.current.as_ref().map(self.outputFor) {
			let level = self
				.findDac(&card)
				.and_then(|dac| dac.level.as_deref())
				.unwrap_or(DEFAULT_LEVEL);
			if has_pops {
				self.fader = Some(Fader::new(&card, level));
			} else {
				setLevel(&card, level);
			}
		}
	}

	fn fadeOut(&mut self) {
		if let Some(fader) = &mut self.fader {
			fader.fadeOut();
		}
	}

	// The Fosi pops when a song starts, unless its volume is low at that moment
	fn startQuietly(&mut self, start: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
		self.fadeOut();
		let old_start = self.readStreamStart();
		let result = start(self);
		if self.fader.is_some() && result.is_ok() {
			let started = Instant::now();
			while started.elapsed() < START_LIMIT {
				let new_start = self.readStreamStart();
				if new_start.is_some() && new_start != old_start {
					break;
				}
				thread::sleep(Duration::from_millis(5));
			}
		}
		if let Some(fader) = &mut self.fader {
			fader.fadeIn();
		}
		result
	}

	fn readStreamStart(&self) -> Option<String> {
		let card = self.current.as_ref()?;
		let status = fs::read_to_string(self.asound.join(&card.id).join("pcm0p/sub0/status")).ok()?;
		findStreamStart(&status)
	}

	fn publishDacs(&self) {
		let current = self.current.as_ref().map(|card| card.id.clone());
		(self.publish)(Update::Dacs {
			cards: self.cards.clone(),
			current,
		});
	}

	fn readSource(&self, source: &Source) -> SourceStatus {
		SourceStatus {
			is_network: source.is_network,
			is_available: self.available.contains(&source.name),
		}
	}

	fn publishStatus(&mut self) {
		let has_network = hasNetwork();
		let status = Status {
			clock: readClock(),
			uptime: readUptime(),
			dac: self.current.as_ref().map(|card| card.name.clone()).unwrap_or_default(),
			sources: self
				.config
				.sources
				.iter()
				.map(|source| self.readSource(source))
				.collect(),
			has_network,
			has_airplay: self.airplay.as_ref().is_some_and(AirPlay::isConnected),
			has_tailscale: has_network && tailscale::isOnline(Path::new(TAILSCALE_SOCKET)),
		};
		if has_network && !isShareLost(&status.sources) {
			self.network_lost_since = None;
		} else {
			self.network_lost_since.get_or_insert_with(Instant::now);
		}
		if self.status.as_ref() != Some(&status) {
			self.status = Some(status.clone());
			(self.publish)(Update::Status(status));
		}
	}

	fn updateAirPlay(&mut self) {
		let wanted = self.current.as_ref().map(|card| card.id.clone());
		let is_outdated = self
			.airplay
			.as_mut()
			.is_some_and(|airplay| airplay.hasStopped() || Some(&airplay.card_id) != wanted.as_ref());
		if is_outdated {
			self.airplay = None;
		}
		if let Some(airplay) = self.airplay.as_mut() {
			airplay.update();
			return;
		}
		let has_waited = self
			.airplay_started
			.is_none_or(|started| started.elapsed() > AIRPLAY_RETRY);
		let Some(card_id) = wanted.filter(|_| has_waited && !self.config.airplay_name.is_empty()) else {
			return;
		};
		self.airplay_started = Some(Instant::now());
		match AirPlay::start(
			&self.airplay_program,
			&self.run_dir,
			&self.config.airplay_name,
			&card_id,
		) {
			Ok(airplay) => self.airplay = Some(airplay),
			Err(error) => {
				eprintln!("!! AirPlay is off, could not start it: {error}");
				self.config.airplay_name.clear();
			}
		}
	}

	fn stopAirPlay(&mut self) {
		let Some(airplay) = self.airplay.as_mut().filter(|airplay| airplay.session.isShown()) else {
			return;
		};
		if !airplay.dropSession(&self.asound) {
			self.airplay = None;
			self.airplay_started = None;
		}
	}

	fn publishPlaying(&mut self) -> Result<(), Error> {
		let was_airplay = self.shown.is_airplay;
		let session = self.airplay.as_ref().map(|airplay| &airplay.session);
		let shown = match session.filter(|session| session.isShown()) {
			Some(session) => Playing {
				file: "airplay".into(),
				title: session.title.clone(),
				artist: session.artist.clone(),
				album: session.album.clone(),
				source: SongSource::None,
				selection: None,
				is_airplay: true,
				is_favourite: false,
				is_playing: session.is_playing,
				elapsed: session.elapsed() as u32,
				duration: session.duration as u32,
			},
			None => Playing {
				is_favourite: self
					.findPlaylist(FAVOURITES)
					.is_some_and(|playlist| playlist.has(&self.playing.file)),
				source: self.findSource(&self.playing.file),
				..self.playing.clone()
			},
		};
		if shown != self.shown {
			self.shown = shown.clone();
			(self.publish)(Update::Playing(shown));
		}
		if !self.shown.is_airplay {
			return if was_airplay { self.loadCover() } else { Ok(()) };
		}
		if let Some(airplay) = self.airplay.as_mut() {
			if airplay.takeNewCover() || !was_airplay {
				(self.publish)(Update::Cover(airplay.session.cover.clone()));
			}
		}
		Ok(())
	}

	fn handle(&mut self, request: Request) -> Result<(), Error> {
		if matches!(
			request,
			Request::Play(_)
				| Request::PlaySong(_)
				| Request::PlayFile(_)
				| Request::PlayInOrder { .. }
				| Request::TogglePlay
				| Request::Next
				| Request::Previous
				| Request::StopAirPlay
		) {
			self.stopAirPlay();
		}
		match request {
			Request::Next
			| Request::Previous
			| Request::PlaySong(_)
			| Request::Search { .. }
			| Request::ChangePlaylist { .. }
			| Request::SetScreenSwitch(..) => {}
			Request::Play(_) | Request::PlayFile(_) | Request::PlayInOrder { .. } => self.skip_to = None,
			_ => self.finishSkip()?,
		}
		match request {
			Request::Play(selection) => self.startQuietly(|worker| worker.play(selection, Order::Shuffled))?,
			Request::PlayFile(file) => {
				self.startQuietly(|worker| worker.play(Selection::All, Order::ShuffledAfter(&file)))?
			}
			Request::PlayInOrder { selection, file } => {
				self.startQuietly(|worker| worker.play(selection, Order::Listed(file.as_deref())))?
			}
			Request::Search {
				text,
				allows_typos,
				reply,
			} => {
				let _ = reply.send(self.search(&Query::new(&text, allows_typos))?);
			}
			Request::PlaySong(id) if self.current.is_some() => {
				let song = self.send(&["playlistid", &id])?;
				if let Some(position) = getField(&song, "Pos").and_then(|position| position.parse().ok()) {
					self.skipTo(position, &song)?;
				}
			}
			Request::TogglePlay if self.playing.is_playing => {
				self.send(&["pause", "1"])?;
			}
			Request::TogglePlay if self.current.is_some() => {
				self.send(&["play"])?;
			}
			Request::Next if self.current.is_some() => {
				self.skip(1)?;
			}
			Request::Previous if self.current.is_some() => {
				self.skip(-1)?;
			}
			Request::PickDac(id) => {
				if let Err(error) = saveSetting(&self.config.data_dir, "dac", &id) {
					eprintln!("!! could not save the DAC: {error}");
				}
				let card = self.cards.iter().find(|card| card.id == id).cloned();
				self.picked = Some(id);
				if card.is_some() {
					self.useCard(card, self.playing.is_playing);
				}
				(self.publish)(Update::Switching(None));
			}
			Request::SetScreenSwitch(switch, is_on) => {
				if let Err(error) = switch.save(&self.config.data_dir, is_on) {
					eprintln!("!! could not save the {switch:?} setting: {error}");
				}
				(self.publish)(Update::ScreenSwitch(switch, is_on));
			}
			Request::Rescan => self.startUpdate()?,
			Request::ToggleFavourite => self.toggleFavourite()?,
			Request::ChangePlaylist { name, change, reply } => {
				let _ = reply.send(self.changePlaylist(&name, change));
			}
			Request::ChangeQueue { change, reply } => {
				let result = self.changeQueue(change).and_then(|id| {
					self.refresh().map_err(|error| error.to_string())?;
					Ok(id)
				});
				let _ = reply.send(result);
			}
			Request::PlaySong(_)
			| Request::TogglePlay
			| Request::Next
			| Request::Previous
			| Request::StopAirPlay
			| Request::Quit => {}
		}
		Ok(())
	}

	fn toggleFavourite(&mut self) -> Result<(), Error> {
		let file = self.playing.file.clone();
		if self.shown.is_airplay || file.is_empty() {
			return Ok(());
		}
		let mut favourites = self.openPlaylist(FAVOURITES);
		if favourites.has(&file) {
			favourites.songs.retain(|song| song.file != file);
		} else {
			favourites.songs.extend(self.findSong(&file)?);
		}
		self.keepPlaylist(favourites)
	}

	fn changePlaylist(&mut self, name: &str, change: PlaylistChange) -> Result<String, String> {
		let explain = |error: Error| error.to_string();
		if let PlaylistChange::Create { file } = change {
			let mut playlist = Playlist::new(&self.chooseName(name, None)?);
			if let Some(file) = file {
				playlist.songs.push(self.findSongToAdd(&file)?);
			}
			let name = playlist.name.clone();
			self.keepPlaylist(playlist).map_err(explain)?;
			return Ok(name);
		}
		if self.findPlaylist(name).is_none() && name != FAVOURITES {
			return Err(format!("The playlist {name} is not there any more"));
		}
		let mut playlist = self.openPlaylist(name);
		let findPlace = |playlist: &Playlist, file: &str| {
			let place = playlist.songs.iter().position(|song| song.file == file);
			place.ok_or(format!("This song is not in {name}"))
		};
		match change {
			PlaylistChange::Create { .. } => {}
			PlaylistChange::Add { file } => {
				if playlist.has(&file) {
					return Err(format!("This song is already in {name}"));
				}
				playlist.songs.push(self.findSongToAdd(&file)?);
			}
			PlaylistChange::Remove { file } => {
				let place = findPlace(&playlist, &file)?;
				let song = playlist.songs.remove(place);
				self.last_removed = Some((name.to_string(), place, song));
			}
			PlaylistChange::Restore { file } => {
				let isSame = |removed: &mut (String, usize, SavedSong)| removed.0 == name && removed.2.file == file;
				let removed = self.last_removed.take_if(isSame);
				let (_, place, song) = removed.ok_or("It is too late to undo this")?;
				if !playlist.has(&file) {
					playlist.songs.insert(place.min(playlist.songs.len()), song);
				}
			}
			PlaylistChange::Move { file, position } => {
				let place = findPlace(&playlist, &file)?;
				let song = playlist.songs.remove(place);
				playlist.songs.insert(position.min(playlist.songs.len()), song);
			}
			PlaylistChange::Rename { .. } | PlaylistChange::Delete if name == FAVOURITES => {
				return Err("Favourites cannot be renamed or deleted".into());
			}
			PlaylistChange::Rename { new_name } => return self.renamePlaylist(name, &new_name),
			PlaylistChange::Delete => {
				deletePlaylist(&playlistDir(&self.config.data_dir), name)
					.map_err(|error| format!("Could not delete the playlist: {error}"))?;
				self.playlists.retain(|other| other.name != name);
				self.publishPlaylists();
				return Ok(name.to_string());
			}
		}
		self.keepPlaylist(playlist).map_err(explain)?;
		Ok(name.to_string())
	}

	fn renamePlaylist(&mut self, name: &str, new_name: &str) -> Result<String, String> {
		let new_name = self.chooseName(new_name, Some(name))?;
		renamePlaylist(&playlistDir(&self.config.data_dir), name, &new_name)
			.map_err(|error| format!("Could not rename the playlist: {error}"))?;
		for playlist in self.playlists.iter_mut().filter(|playlist| playlist.name == name) {
			playlist.name = new_name.clone();
		}
		sortPlaylists(&mut self.playlists);
		if self.selection == Some(Selection::Playlist(name.to_string())) {
			self.selection = Some(Selection::Playlist(new_name.clone()));
		}
		self.publishPlaylists();
		Ok(new_name)
	}

	fn chooseName(&self, text: &str, old_name: Option<&str>) -> Result<String, String> {
		let name = cleanName(text).ok_or("Type a name for the playlist")?;
		let names = self.playlists.iter().map(|playlist| playlist.name.as_str());
		let mut others = names.chain([FAVOURITES]).filter(|other| Some(*other) != old_name);
		match others.find(|other| other.to_lowercase() == name.to_lowercase()) {
			Some(taken) => Err(format!("There is already a playlist called {taken}")),
			None => Ok(name),
		}
	}

	fn findSongToAdd(&mut self, file: &str) -> Result<SavedSong, String> {
		let song = self.findSong(file).map_err(|error| error.to_string())?;
		song.ok_or("This song is not there any more".into())
	}

	fn changeQueue(&mut self, change: QueueChange) -> Result<String, String> {
		match change {
			QueueChange::Move { id, after } => {
				self.findUpcomingSong(&id)?;
				self.placeAfter(&id, after.as_deref())?;
				Ok(id)
			}
			QueueChange::Remove { id } => {
				let (position, file) = self.findUpcomingSong(&id)?;
				let length = self.queue_position.map_or(1, |(_, length)| length.max(1));
				let before = ((position + length - 1) % length).to_string();
				let before = self
					.send(&["playlistinfo", &before])
					.map_err(|error| error.to_string())?;
				self.send(&["deleteid", &id]).map_err(|error| error.to_string())?;
				let after = getField(&before, "Id").map(str::to_string);
				self.last_unqueued = Some(QueuedSong {
					id: id.clone(),
					file,
					after,
				});
				Ok(id)
			}
			QueueChange::Restore { id } => {
				let song = self.last_unqueued.take_if(|song| song.id == id);
				let song = song.ok_or("It is too late to undo this")?;
				let added = self.send(&["addid", &song.file]).map_err(|error| error.to_string())?;
				let id = getField(&added, "Id").unwrap_or_default().to_string();
				// The song before it can be gone by now
				let after = song.after.filter(|after| self.findQueued(after).is_ok());
				self.placeAfter(&id, after.as_deref())?;
				Ok(id)
			}
		}
	}

	fn findQueued(&mut self, id: &str) -> Result<(usize, String), String> {
		let song = self.send(&["playlistid", id]).unwrap_or_default();
		let position = getField(&song, "Pos").and_then(|position| position.parse().ok());
		let file = getField(&song, "file").map(str::to_string);
		position.zip(file).ok_or("This song is not in the list any more".into())
	}

	fn findUpcomingSong(&mut self, id: &str) -> Result<(usize, String), String> {
		if self.readCurrentId()?.as_deref() == Some(id) {
			return Err("This song is playing now".into());
		}
		self.findQueued(id)
	}

	fn readCurrentId(&mut self) -> Result<Option<String>, String> {
		let status = self.send(&["status"]).map_err(|error| error.to_string())?;
		Ok(getField(&status, "songid").map(str::to_string))
	}

	fn placeAfter(&mut self, id: &str, after: Option<&str>) -> Result<(), String> {
		let after = match after {
			Some(after) => after.to_string(),
			None => self.readCurrentId()?.ok_or("Nothing is playing")?,
		};
		let (old_position, _) = self.findQueued(id)?;
		let (place, _) = self.findQueued(&after)?;
		// Taking the song out first moves the songs behind it up by one
		let position = if old_position <= place { place } else { place + 1 };
		self.send(&["moveid", id, &position.to_string()])
			.map(|_| ())
			.map_err(|error| error.to_string())
	}

	fn findPlaylist(&self, name: &str) -> Option<&Playlist> {
		self.playlists.iter().find(|playlist| playlist.name == name)
	}

	fn openPlaylist(&self, name: &str) -> Playlist {
		self.findPlaylist(name).cloned().unwrap_or_else(|| Playlist::new(name))
	}

	fn storePlaylist(&mut self, playlist: Playlist) -> Result<(), Error> {
		savePlaylist(&playlistDir(&self.config.data_dir), &playlist)
			.map_err(|error| Error::Rejected(format!("could not save the playlist: {error}")))?;
		self.playlists.retain(|other| other.name != playlist.name);
		self.playlists.push(playlist);
		sortPlaylists(&mut self.playlists);
		Ok(())
	}

	fn keepPlaylist(&mut self, playlist: Playlist) -> Result<(), Error> {
		let is_favourites = playlist.name == FAVOURITES;
		self.storePlaylist(playlist)?;
		if is_favourites {
			self.publishGenres();
		}
		self.publishPlaylists();
		self.publishPlaying()
	}

	// Playlists from other programs can have only the file names
	fn completePlaylists(&mut self) -> Result<(), Error> {
		for mut playlist in self.playlists.clone() {
			let mut has_changed = false;
			for song in playlist.songs.iter_mut().filter(|song| song.title.is_empty()) {
				if let Some(found) = self.findSong(&song.file)? {
					*song = found;
					has_changed = true;
				}
			}
			if has_changed {
				self.storePlaylist(playlist)?;
			}
		}
		Ok(())
	}

	fn findSong(&mut self, file: &str) -> Result<Option<SavedSong>, Error> {
		let song = self.send(&["find", &format!("(file == {})", quote(file))])?;
		Ok(getField(&song, "file").map(|file| SavedSong {
			file: file.to_string(),
			title: readTitle(&song),
			artist: getField(&song, "Artist").unwrap_or_default().to_string(),
			album: getField(&song, "Album").unwrap_or_default().to_string(),
			seconds: readSeconds(&song),
		}))
	}

	fn listPlaylistSongs(&self, name: &str) -> Vec<String> {
		let songs = self.findPlaylist(name).into_iter().flat_map(|playlist| &playlist.songs);
		let available = songs.filter(|song| self.isAvailable(&song.file));
		available.map(|song| song.file.clone()).collect()
	}

	fn isAvailable(&self, file: &str) -> bool {
		self.available.iter().any(|source| isInSource(file, source))
	}

	fn listSong(&self, song: &SavedSong) -> ListedSong {
		let file_name = Path::new(&song.file).file_stem().unwrap_or_default().to_string_lossy();
		ListedSong {
			file: song.file.clone(),
			title: if song.title.is_empty() {
				file_name.into()
			} else {
				song.title.clone()
			},
			artist: song.artist.clone(),
			seconds: song.seconds,
			is_available: self.isAvailable(&song.file),
		}
	}

	fn publishGenres(&self) {
		let Some(library) = &self.library else { return };
		let mut genres = library.genres.clone();
		let song_count = self.listPlaylistSongs(FAVOURITES).len() as u32;
		if song_count > 0 && !genres.is_empty() {
			let selection = Selection::Favourites;
			genres.insert(1, Group { selection, song_count });
		}
		(self.publish)(Update::Genres(genres));
	}

	fn publishPlaylists(&self) {
		let mut playlists = self.playlists.clone();
		if self.findPlaylist(FAVOURITES).is_none() {
			playlists.push(Playlist::new(FAVOURITES));
			sortPlaylists(&mut playlists);
		}
		let groups = playlists.into_iter().map(|playlist| PlaylistGroup {
			song_count: self.listPlaylistSongs(&playlist.name).len() as u32,
			songs: playlist.songs.iter().map(|song| self.listSong(song)).collect(),
			name: playlist.name,
		});
		(self.publish)(Update::Playlists(groups.collect()));
	}

	fn skip(&mut self, step: isize) -> Result<(), Error> {
		let Some((position, length)) = self.queue_position else {
			return Ok(());
		};
		let start = self.skip_to.unwrap_or(position) as isize;
		let target = (start + step).rem_euclid(length as isize) as usize;
		let song = self.send(&["playlistinfo", &target.to_string()])?;
		self.skipTo(target, &song)
	}

	fn skipTo(&mut self, position: usize, song: &Fields) -> Result<(), Error> {
		let was_playing = self.skip_to.is_none() && self.playing.is_playing;
		self.skipped_at = Instant::now();
		self.resume_point = None;
		self.skip_to = Some(position);
		self.playing = Playing {
			is_playing: true,
			..readPlaying(song, song, self.selection.as_ref())
		};
		let _ = self
			.fetcher
			.send(musicDir(&self.config.data_dir).join(&self.playing.file));
		self.publishPlaying()?;
		if let Some((version, _)) = self.queue_place.clone() {
			self.loadUpcoming(&version)?;
		}
		if was_playing && self.fader.is_some() {
			self.fadeOut();
		} else if was_playing {
			self.send(&["pause", "1"])?;
		}
		Ok(())
	}

	fn finishSkip(&mut self) -> Result<(), Error> {
		let Some(position) = self.skip_to.take() else {
			return Ok(());
		};
		self.needs_cover = true;
		self.startQuietly(|worker| worker.send(&["play", &position.to_string()]).map(|_| ()))
	}

	fn play(&mut self, selection: Selection, order: Order) -> Result<(), Error> {
		if self.current.is_none() {
			return Ok(());
		}
		let playlist_songs = match &selection {
			Selection::Favourites | Selection::Playlist(_) => {
				let songs = self.listPlaylistSongs(selection.title());
				if songs.is_empty() {
					return Ok(());
				}
				songs
			}
			_ => Vec::new(),
		};
		if self.fader.is_none() {
			self.setVolume();
		}
		self.resume_point = None;
		self.last_unqueued = None;
		self.send(&["clear"])?;
		match &selection {
			Selection::All => match self.availableFilter(None) {
				Some(filter) => self.send(&["findadd", &filter]).map(|_| ())?,
				None => self.send(&["add", "/"]).map(|_| ())?,
			},
			Selection::Favourites | Selection::Playlist(_) => self.addSongs(&playlist_songs)?,
			Selection::Unsorted => self.addMatches("genre", "")?,
			Selection::Genre(name) => self.addMatches("genre", name)?,
			Selection::Artist(name) => self.addMatches("albumartist", name)?,
			Selection::Album { title, artist } => self.addAlbum(title, artist)?,
		};
		self.send(&["random", "0"])?;
		self.send(&["repeat", "1"])?;
		// Shuffling the queue, not MPD's random mode, keeps Previous in order
		if !matches!(selection, Selection::Album { .. }) && !matches!(order, Order::Listed(_)) {
			self.send(&["shuffle"])?;
		}
		let mut position = "0".to_string();
		if let Order::ShuffledAfter(file) | Order::Listed(Some(file)) = order {
			let song = self.send(&["playlistfind", &format!("(file == {})", quote(file))])?;
			if let (Some(id), Some(place)) = (getField(&song, "Id"), getField(&song, "Pos")) {
				match order {
					Order::Listed(_) => position = place.to_string(),
					_ => self.send(&["moveid", id, "0"]).map(|_| ())?,
				}
			}
		}
		self.send(&["play", &position])?;
		self.selection = Some(selection);
		Ok(())
	}

	fn search(&mut self, query: &Query) -> Result<FoundSongs, Error> {
		let index = match self.song_index.take() {
			Some(index) => index,
			None => self.loadSongIndex()?,
		};
		let mut songs = index.find(query);
		self.song_index = Some(index);
		let has_more = songs.len() > SEARCH_LIMIT;
		songs.truncate(SEARCH_LIMIT);
		Ok(FoundSongs { songs, has_more })
	}

	fn loadSongIndex(&mut self) -> Result<Index<FoundSong>, Error> {
		let mut songs = Vec::new();
		for source in self.available.clone() {
			let filter = format!("(base {})", quote(&source));
			// MPD closes the connection when one answer is too large
			for start in (0..).step_by(INDEX_STEP) {
				let window = format!("{start}:{}", start + INDEX_STEP);
				let found = readFoundSongs(&self.send(&["find", &filter, "window", &window])?);
				let is_last = found.len() < INDEX_STEP;
				songs.extend(found);
				if is_last {
					break;
				}
			}
		}
		Ok(Index::new(songs))
	}

	fn addMatches(&mut self, tag: &str, value: &str) -> Result<(), Error> {
		let filter = self.availableFilter(Some(tagFilter(tag, value))).unwrap_or_default();
		self.send(&["findadd", &filter]).map(|_| ())
	}

	fn addSongs(&mut self, files: &[String]) -> Result<(), Error> {
		for file in files {
			match self.send(&["add", file]) {
				Err(Error::Rejected(message)) => eprintln!("!! skipped a song: {message}"),
				result => result.map(|_| ())?,
			}
		}
		Ok(())
	}

	fn addAlbum(&mut self, title: &str, artist: &str) -> Result<(), Error> {
		let filter = format!(
			"({} AND {})",
			tagFilter("album", title),
			tagFilter("albumartist", artist)
		);
		let filter = self.availableFilter(Some(filter)).unwrap_or_default();
		for file in sortTracks(&self.send(&["find", &filter])?) {
			self.send(&["add", &file])?;
		}
		Ok(())
	}

	fn refresh(&mut self) -> Result<(), Error> {
		let mut status = self.send(&["status"])?;
		if getField(&status, "error").is_some() && self.isDacGone() {
			self.checkHardware();
			status = self.send(&["status"])?;
		}
		if self.is_updating && getField(&status, "updating_db").is_none() {
			self.is_updating = false;
			self.loadLibrary()?;
			(self.publish)(Update::Scanning(false));
		}
		let readNumber = |name| getField(&status, name).and_then(|value| value.parse().ok());
		self.queue_position = readNumber("song").zip(readNumber("playlistlength"));
		let song = self.send(&["currentsong"])?;
		let playing = readPlaying(&status, &song, self.selection.as_ref());
		let has_new_song = playing.file != self.playing.file;
		self.playing = playing;
		self.publishPlaying()?;
		self.updateNotice(&status);
		if has_new_song {
			self.needs_cover = !self.shown.is_airplay;
		}
		self.loadUpcoming(getField(&status, "playlist").unwrap_or_default())?;
		if self.lost_since.is_none() {
			self.resumeAfterDropout(getField(&status, "state"))?;
		}
		Ok(())
	}

	// The queue repeats, so MPD only stops by itself when it cannot read the songs
	fn resumeAfterDropout(&mut self, state: Option<&str>) -> Result<(), Error> {
		if state == Some("play") {
			if self.playing.elapsed > 0 {
				self.resume_point = Some((self.playing.file.clone(), self.playing.elapsed));
				self.resume_tries = 0;
			}
			return Ok(());
		}
		let Some((file, elapsed)) = self.resume_point.take() else {
			return Ok(());
		};
		if state != Some("stop") || self.resume_tries >= MAX_RESUME_TRIES {
			return Ok(());
		}
		self.resume_tries += 1;
		let song = self.send(&["playlistfind", &format!("(file == {})", quote(&file))])?;
		if let Some(position) = getField(&song, "Pos") {
			self.send(&["seek", position, &elapsed.to_string()])?;
			self.resume_point = Some((file, elapsed));
		}
		Ok(())
	}

	fn isDacGone(&self) -> bool {
		self.current
			.as_ref()
			.is_some_and(|current| !self.listNamedCards().contains(current))
	}

	fn updateNotice(&mut self, status: &Fields) {
		let has_network = self.status.as_ref().is_some_and(|status| status.has_network);
		let network_notice = self
			.network_lost_since
			.map_or("", |lost_since| describeNetwork(has_network, lost_since.elapsed()));
		let error = getField(status, "error").filter(|error| !self.isAboutMissingSource(error));
		let notice = if self.current.is_none() {
			"No DAC is connected".to_string()
		} else if self.lost_since.is_some() {
			"The music drive is disconnected".to_string()
		} else if self.available.is_empty() {
			let names: Vec<_> = self.config.sources.iter().map(|source| source.name.as_str()).collect();
			format!("No music found. Connect: {}", names.join(", "))
		} else if !network_notice.is_empty() {
			network_notice.to_string()
		} else {
			error.unwrap_or_default().to_string()
		};
		self.showNotice(notice);
	}

	// MPD keeps the error of a song that it could not open, long after the next song plays
	fn isAboutMissingSource(&self, error: &str) -> bool {
		self.config
			.sources
			.iter()
			.any(|source| !self.available.contains(&source.name) && error.contains(&format!("/{}/", source.name)))
	}

	fn loadLibrary(&mut self) -> Result<(), Error> {
		self.song_index = None;
		let filter = self.availableFilter(None);
		let query = |start: &[&'static str], end: &[&'static str]| {
			let mut query: Vec<String> = start.iter().map(|word| word.to_string()).collect();
			query.extend(filter.clone());
			query.extend(end.iter().map(|word| word.to_string()));
			query
		};
		let queries = [
			query(if filter.is_some() { &["count"] } else { &["stats"] }, &[]),
			query(&["count"], &["group", "genre"]),
			// MPD uses the artist of a song that has no album artist
			query(&["count"], &["group", "albumartist"]),
			query(&["list", "album"], &["group", "albumartist"]),
		];
		let mut results = Vec::new();
		for query in &queries {
			let query: Vec<_> = query.iter().map(String::as_str).collect();
			results.push(self.send(&query)?);
		}
		let total = getField(&results[0], "songs")
			.and_then(|count| count.parse().ok())
			.unwrap_or(0);
		let genres = readGenres(&results[1], total);
		let artists = readArtists(&results[2]);
		let albums = readAlbums(&results[3]);
		let library = Some(Library {
			genres,
			artists,
			albums,
		});
		// New lists scroll the screen back to the top, so a scan that finds nothing must not send them
		if library == self.library {
			return Ok(());
		}
		self.library = library;
		self.completePlaylists()?;
		self.publishGenres();
		self.publishPlaylists();
		if let Some(library) = &self.library {
			(self.publish)(Update::Artists(library.artists.clone()));
			(self.publish)(Update::Albums(library.albums.clone()));
		}
		Ok(())
	}

	fn loadUpcoming(&mut self, version: &str) -> Result<(), Error> {
		let queue_place = self
			.queue_position
			.map(|(position, _)| (version.to_string(), self.skip_to.unwrap_or(position)));
		if queue_place == self.queue_place {
			return Ok(());
		}
		let mut songs = Vec::new();
		if let (Some((_, position)), Some((_, length))) = (&queue_place, self.queue_position) {
			for (start, end) in findUpcoming(*position, length) {
				songs.extend(readSongs(&self.send(&["playlistinfo", &format!("{start}:{end}")])?));
			}
		}
		self.queue_place = queue_place;
		(self.publish)(Update::Upcoming(songs));
		Ok(())
	}

	fn loadCover(&mut self) -> Result<(), Error> {
		self.needs_cover = false;
		let mut cover = Vec::new();
		if let (Some(server), false) = (self.server.as_mut(), self.playing.file.is_empty()) {
			cover = match server.client.readCover(&self.playing.file) {
				Err(Error::Rejected(_)) => Vec::new(),
				result => result?,
			};
		}
		(self.publish)(Update::Cover(cover));
		Ok(())
	}
}

pub fn playlistDir(data_dir: &Path) -> PathBuf {
	data_dir.join("playlists")
}

fn isInSource(file: &str, source: &str) -> bool {
	file.strip_prefix(source).is_some_and(|rest| rest.starts_with('/'))
}

// The Pi has no clock battery, so the time is wrong after a power cut until the network sets it
fn readClock() -> String {
	if cfg!(target_os = "linux") && !Path::new("/run/systemd/timesync/synchronized").exists() {
		return String::new();
	}
	chrono::Local::now().format("%H:%M").to_string()
}

fn readUptime() -> String {
	let text = fs::read_to_string("/proc/uptime").unwrap_or_default();
	let seconds = text.split('.').next().and_then(|seconds| seconds.parse().ok());
	seconds.map(formatUptime).unwrap_or_default()
}

fn formatUptime(seconds: u64) -> String {
	let minutes = seconds / 60;
	match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
		(0, 0, minutes) => format!("Up {minutes}m"),
		(0, hours, minutes) => format!("Up {hours}h {minutes}m"),
		(days, hours, _) => format!("Up {days}d {hours}h"),
	}
}

fn isShareLost(sources: &[SourceStatus]) -> bool {
	sources.iter().any(|source| source.is_network && !source.is_available)
}

fn describeNetwork(has_network: bool, lost_for: Duration) -> &'static str {
	if lost_for < NETWORK_GRACE || lost_for > NETWORK_GRACE + NETWORK_NOTICE_TIME {
		""
	} else if has_network {
		"The network music is not reachable"
	} else {
		"The network is disconnected"
	}
}

fn hasNetwork() -> bool {
	fs::read_to_string("/proc/net/route").map_or(true, |routes| hasDefaultRoute(&routes))
}

fn hasDefaultRoute(routes: &str) -> bool {
	routes
		.lines()
		.any(|route| route.split_whitespace().nth(1) == Some("00000000"))
}

fn tagFilter(tag: &str, value: &str) -> String {
	format!("({tag} == {})", quote(value))
}

fn sortTracks(fields: &Fields) -> Vec<String> {
	let mut songs: Vec<_> = fields
		.chunk_by(|_, (key, _)| key != "file")
		.map(|song| {
			let file = getField(song, "file").unwrap_or_default();
			(readNumber(song, "Disc"), readNumber(song, "Track"), file.to_string())
		})
		.collect();
	songs.sort();
	songs.into_iter().map(|(_, _, file)| file).collect()
}

// Some tags hold the total too, such as 3/12
fn readNumber(song: &[(String, String)], name: &str) -> u32 {
	let value = getField(song, name).unwrap_or_default();
	value
		.split('/')
		.next()
		.and_then(|number| number.trim().parse().ok())
		.unwrap_or(0)
}

fn readGenres(fields: &Fields, total: u32) -> Vec<Group> {
	if total == 0 {
		return Vec::new();
	}
	let all = Group {
		selection: Selection::All,
		song_count: total,
	};
	let genres = readCounts(fields, "Genre").into_iter().map(|(name, song_count)| Group {
		selection: if name.is_empty() {
			Selection::Unsorted
		} else {
			Selection::Genre(name)
		},
		song_count,
	});
	std::iter::once(all).chain(genres).collect()
}

fn readArtists(fields: &Fields) -> Vec<Group> {
	let artists = readCounts(fields, "AlbumArtist").into_iter();
	artists
		.map(|(name, song_count)| Group {
			selection: Selection::Artist(name),
			song_count,
		})
		.collect()
}

fn readCounts(fields: &Fields, tag: &str) -> Vec<(String, u32)> {
	let mut counts = Vec::new();
	let mut name = "";
	for (key, value) in fields {
		if key == tag {
			name = value;
		} else if key == "songs" {
			counts.push((name.to_string(), value.parse().unwrap_or(0)));
		}
	}
	counts.retain(|(_, song_count)| *song_count > 0);
	counts.sort_by_key(|(name, _)| (name.is_empty(), name.to_lowercase()));
	counts
}

fn readAlbums(fields: &Fields) -> Vec<Selection> {
	let mut albums = Vec::new();
	let mut artist = "";
	for (key, value) in fields {
		if key == "AlbumArtist" {
			artist = value;
		} else if key == "Album" && !value.is_empty() {
			albums.push((value.to_string(), artist.to_string()));
		}
	}
	albums.sort_by_key(|(title, artist)| (title.to_lowercase(), artist.to_lowercase()));
	albums
		.into_iter()
		.map(|(title, artist)| Selection::Album { title, artist })
		.collect()
}

fn findStreamStart(status: &str) -> Option<String> {
	let time = status.lines().find(|line| line.starts_with("trigger_time"))?;
	status.contains("RUNNING").then(|| time.to_string())
}

fn startFetcher() -> Sender<PathBuf> {
	let (fetcher, songs) = channel::<PathBuf>();
	thread::spawn(move || {
		while let Ok(song) = songs.recv() {
			// Fetching every skipped song from a network share at once delays the one that plays
			let newest = songs.try_iter().last().unwrap_or(song);
			let _ = fetchStart(&newest);
		}
	});
	fetcher
}

fn fetchStart(song: &Path) -> io::Result<()> {
	File::open(song)?.read_exact(&mut vec![0; FETCH_SIZE])
}

// The queue repeats, so the songs at its start come after the last one
fn findUpcoming(position: usize, length: usize) -> Vec<(usize, usize)> {
	let next = position + 1;
	let end = length.min(next + UPCOMING_LIMIT);
	let wrapped = position.min(UPCOMING_LIMIT - end.saturating_sub(next));
	[(next, end), (0, wrapped)]
		.into_iter()
		.filter(|(start, end)| start < end)
		.collect()
}

fn readSongs(fields: &Fields) -> Vec<UpcomingSong> {
	fields
		.chunk_by(|_, (key, _)| key != "file")
		.map(|song| UpcomingSong {
			id: getField(song, "Id").unwrap_or_default().to_string(),
			file: getField(song, "file").unwrap_or_default().to_string(),
			title: readTitle(song),
			artist: getField(song, "Artist").unwrap_or_default().to_string(),
			seconds: readSeconds(song),
		})
		.collect()
}

fn readSeconds(song: &[(String, String)]) -> u32 {
	let duration = getField(song, "duration").and_then(|value| value.parse::<f64>().ok());
	duration.unwrap_or(0.0).round() as u32
}

fn readFoundSongs(fields: &Fields) -> Vec<(FoundSong, Vec<String>)> {
	fields
		.chunk_by(|_, (key, _)| key != "file")
		.filter(|song| getField(song, "file").is_some())
		.map(|song| {
			let found = FoundSong {
				file: getField(song, "file").unwrap_or_default().to_string(),
				title: readTitle(song),
				artist: getField(song, "Artist").unwrap_or_default().to_string(),
			};
			let texts = vec![
				found.title.clone(),
				joinTags(song, &["Artist", "AlbumArtist"]),
				joinTags(song, &["Album"]),
				joinTags(song, &["Genre", "Composer", "Performer", "Date"]),
			];
			(found, texts)
		})
		.collect()
}

fn joinTags(song: &[(String, String)], names: &[&str]) -> String {
	let tags = song.iter().filter(|(key, _)| names.contains(&key.as_str()));
	tags.map(|(_, value)| value.as_str()).collect::<Vec<_>>().join(" ")
}

fn readTitle(song: &[(String, String)]) -> String {
	let file = Path::new(getField(song, "file").unwrap_or_default());
	let file_name = file.file_stem().unwrap_or_default().to_string_lossy();
	getField(song, "Title").unwrap_or(&file_name).to_string()
}

fn readPlaying(status: &Fields, song: &Fields, selection: Option<&Selection>) -> Playing {
	let Some(file) = getField(song, "file") else {
		return Playing::default();
	};
	let seconds = |name| {
		getField(status, name)
			.and_then(|value| value.parse::<f64>().ok())
			.unwrap_or(0.0) as u32
	};
	Playing {
		file: file.to_string(),
		title: readTitle(song),
		artist: getField(song, "Artist").unwrap_or_default().to_string(),
		album: getField(song, "Album").unwrap_or_default().to_string(),
		source: SongSource::None,
		selection: selection.cloned(),
		is_airplay: false,
		is_favourite: false,
		is_playing: getField(status, "state") == Some("play"),
		elapsed: seconds("elapsed"),
		duration: seconds("duration"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::airplay::pauseMusic;
	use crate::config::Source;
	use crate::thumbnails::{Subject, Thumbnails};
	use std::io::{Read, Write};
	use std::net::TcpStream;
	use std::os::unix::fs::PermissionsExt;
	use std::process::Command;
	use std::sync::mpsc::{channel, Sender};
	use std::thread;

	const TEST_PORT: u16 = 16600;

	fn fields(pairs: &[(&str, &str)]) -> Fields {
		pairs
			.iter()
			.map(|(key, value)| (key.to_string(), value.to_string()))
			.collect()
	}

	#[test]
	fn putsAllFirstAndUnsortedLast() {
		let counts = fields(&[
			("Genre", ""),
			("songs", "3"),
			("Genre", "rock"),
			("songs", "2"),
			("Genre", "Jazz"),
			("songs", "1"),
		]);
		let genres = readGenres(&counts, 6);
		let titles: Vec<_> = genres
			.iter()
			.map(|genre| (genre.selection.title(), genre.song_count))
			.collect();
		assert_eq!(titles, [("All Music", 6), ("Jazz", 1), ("rock", 2), ("Unsorted", 3)]);
		assert!(readGenres(&Fields::new(), 0).is_empty());
	}

	#[test]
	fn listsAlbumsWithTheirArtist() {
		let albums = readAlbums(&fields(&[
			("AlbumArtist", "Boston"),
			("Album", ""),
			("Album", "Third Stage"),
			("AlbumArtist", "Someone"),
			("Album", "a first one"),
		]));
		let album = |title: &str, artist: &str| Selection::Album {
			title: title.into(),
			artist: artist.into(),
		};
		assert_eq!(
			albums,
			[album("a first one", "Someone"), album("Third Stage", "Boston")]
		);
	}

	#[test]
	fn sortsTracksByDiscAndNumber() {
		let files = sortTracks(&fields(&[
			("file", "a"),
			("Track", "10/12"),
			("Disc", "1"),
			("file", "b"),
			("Track", "1"),
			("Disc", "2"),
			("file", "c"),
			("Track", "2/12"),
			("Disc", "1"),
		]));
		assert_eq!(files, ["c", "a", "b"]);
	}

	#[test]
	fn findsUpcomingAroundTheEndOfTheQueue() {
		assert_eq!(findUpcoming(0, 7), [(1, 7)]);
		assert_eq!(findUpcoming(4, 7), [(5, 7), (0, 4)]);
		assert_eq!(findUpcoming(6, 7), [(0, 6)]);
		assert_eq!(findUpcoming(0, 1), []);
		assert_eq!(findUpcoming(10, 500), [(11, 61)]);
		assert_eq!(findUpcoming(490, 500), [(491, 500), (0, 41)]);
	}

	#[test]
	fn readsSongsWithoutTitles() {
		let songs = readSongs(&fields(&[
			("file", "USB/One.mp3"),
			("Id", "4"),
			("file", "USB/Two.mp3"),
			("Title", "Second"),
			("Artist", "Someone"),
			("Id", "9"),
		]));
		let texts: Vec<_> = songs
			.iter()
			.map(|song| (song.id.as_str(), song.title.as_str(), song.artist.as_str()))
			.collect();
		assert_eq!(texts, [("4", "One", ""), ("9", "Second", "Someone")]);
	}

	#[test]
	fn showsUptimeInShortForm() {
		assert_eq!(formatUptime(59), "Up 0m");
		assert_eq!(formatUptime(2 * 3600 + 5 * 60), "Up 2h 5m");
		assert_eq!(formatUptime(86400), "Up 1d 0h");
		assert_eq!(formatUptime(400 * 86400 + 3 * 3600), "Up 400d 3h");
	}

	#[test]
	fn tellsALostShareFromALostDrive() {
		let source = |is_network, is_available| SourceStatus {
			is_network,
			is_available,
		};
		assert!(isShareLost(&[source(false, true), source(true, false)]));
		assert!(!isShareLost(&[source(false, false), source(true, true)]));
	}

	#[test]
	fn describesALostNetworkForAWhile() {
		let end = NETWORK_GRACE + NETWORK_NOTICE_TIME;
		assert_eq!(describeNetwork(false, Duration::ZERO), "");
		assert_eq!(describeNetwork(false, NETWORK_GRACE), "The network is disconnected");
		assert_eq!(describeNetwork(true, end), "The network music is not reachable");
		assert_eq!(describeNetwork(true, end + TICK), "");
	}

	#[test]
	fn findsDefaultRoute() {
		let header = "Iface\tDestination\tGateway\n";
		assert!(hasDefaultRoute(&format!("{header}eth0\t00000000\t0100000A\n")));
		assert!(!hasDefaultRoute(&format!("{header}eth0\t0000000A\t00000000\n")));
	}

	// Sends what Shairport Sync does when a phone starts to play
	const RECEIVER: &str = r#"#!/bin/sh
folder=$(dirname "$2")
item() {
	printf '<item><type>0</type><code>%s</code><length>1</length>\n<data encoding="base64">\n%s</data></item>\n' "$1" "$2"
}
trap 'exit 0' TERM
while :; do
	if rm "$folder/airplay-begins" 2>/dev/null; then
		item 61626567 ""
		item 6d696e6d U29uZw==
		item 50494354 anBlZw==
	fi
	sleep 0.1
done
"#;

	struct Harness {
		folder: PathBuf,
		requests: Sender<Request>,
		updates: Receiver<Update>,
	}

	impl Harness {
		fn waitFor(&self, what: &str, matches: impl Fn(&Update) -> bool) -> Update {
			let deadline = Instant::now() + Duration::from_secs(15);
			while let Ok(update) = self
				.updates
				.recv_timeout(deadline.saturating_duration_since(Instant::now()))
			{
				if matches(&update) {
					return update;
				}
			}
			panic!("timed out waiting for {what}");
		}

		fn waitForSong(&self, what: &str, matches: impl Fn(&Playing) -> bool) -> Playing {
			match self.waitFor(
				what,
				|update| matches!(update, Update::Playing(playing) if matches(playing)),
			) {
				Update::Playing(playing) => playing,
				_ => unreachable!(),
			}
		}

		fn stopMpd(&self) {
			let mut stream = TcpStream::connect(("127.0.0.1", TEST_PORT)).unwrap();
			stream.write_all(b"stop\nclose\n").unwrap();
			stream.read_to_end(&mut Vec::new()).unwrap();
		}

		fn setCards(&self, ids: &[&str]) {
			let lines: String = ids
				.iter()
				.map(|id| format!(" 0 [{id}]: USB-Audio - {id} DAC\n"))
				.collect();
			for id in ids {
				fs::create_dir_all(self.folder.join("asound").join(id)).unwrap();
				fs::write(self.folder.join("asound").join(id).join("usbid"), "").unwrap();
			}
			fs::write(self.folder.join("asound/cards"), lines).unwrap();
		}
	}

	#[test]
	fn showsWhyMpdDidNotStart() {
		let folder = std::env::temp_dir().join(format!("hi-pi-no-mpd-{}", std::process::id()));
		fs::create_dir_all(&folder).unwrap();
		let config = Config {
			rotation: 0,
			sleep_minutes: 0,
			brightness: 100,
			dim_brightness: 15,
			airplay_name: String::new(),
			web_port: None,
			data_dir: folder.clone(),
			dacs: Vec::new(),
			sources: Vec::new(),
		};
		let busy_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let port = busy_port.local_addr().unwrap().port();
		let (requests, received) = channel();
		let (publish, updates) = channel();
		let worker = Worker::new(
			config,
			folder.join("asound"),
			port,
			|_| Output::Silent,
			move |update| {
				let _ = publish.send(update);
			},
		);
		requests.send(Request::Quit).unwrap();
		worker.run(received);
		let has_notice = updates
			.iter()
			.any(|update| matches!(update, Update::Notice(notice) if notice.contains("already in use")));
		fs::remove_dir_all(&folder).unwrap();
		assert!(has_notice);
	}

	#[test]
	#[ignore = "needs mpd"]
	fn startsMpdOnceWithTheConnectedDacs() {
		let folder = std::env::temp_dir().join(format!("hi-pi-start-{}", std::process::id()));
		let asound = folder.join("asound");
		fs::create_dir_all(asound.join("Audio")).unwrap();
		fs::write(asound.join("Audio/usbid"), "").unwrap();
		fs::write(asound.join("cards"), " 0 [Audio]: USB-Audio - Fosi\n").unwrap();
		let config = Config {
			rotation: 0,
			sleep_minutes: 0,
			brightness: 100,
			dim_brightness: 15,
			airplay_name: String::new(),
			web_port: None,
			data_dir: folder.clone(),
			dacs: Vec::new(),
			sources: Vec::new(),
		};
		let free_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let port = free_port.local_addr().unwrap().port();
		drop(free_port);
		let mut worker = Worker::new(config, asound, port, |_| Output::Silent, |_| {});
		worker.checkHardware();
		let is_ready = worker.server.as_ref().is_some_and(|server| server.hasOutput("Audio"));
		worker.stopServer();
		fs::remove_dir_all(&folder).unwrap();
		assert!(is_ready, "the first start should already know the DAC");
	}

	#[test]
	fn findsWhenTheStreamStarted() {
		let running = "state: RUNNING\nowner_pid   : 1\ntrigger_time: 5709.769237743\n";
		assert_eq!(
			findStreamStart(running).as_deref(),
			Some("trigger_time: 5709.769237743")
		);
		assert_eq!(findStreamStart(&running.replace("RUNNING", "SETUP")), None);
		assert_eq!(findStreamStart("closed\n"), None);
	}

	#[test]
	fn findsTheSourceOfASong() {
		assert!(isInSource("Network/a.mp3", "Network"));
		assert!(!isInSource("Network 2/a.mp3", "Network"));
		assert!(!isInSource("", "Network"));
	}

	#[test]
	#[ignore = "needs mpd and ffmpeg"]
	fn keepsPlayingWhenAnotherSourceIsLost() {
		let folder = std::env::temp_dir().join(format!("hi-pi-share-{}", std::process::id()));
		let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/test-songs.sh");
		for name in ["usb", "share"] {
			assert!(Command::new("sh")
				.arg(script)
				.arg(folder.join(name))
				.status()
				.unwrap()
				.success());
		}
		fs::create_dir_all(folder.join("data")).unwrap();
		fs::create_dir_all(folder.join("asound")).unwrap();
		let source = |name: &str, path: &str, is_network| Source {
			name: name.into(),
			path: folder.join(path),
			is_network,
		};
		let config = Config {
			rotation: 0,
			sleep_minutes: 0,
			brightness: 100,
			dim_brightness: 15,
			airplay_name: String::new(),
			web_port: None,
			data_dir: folder.join("data"),
			dacs: Vec::new(),
			sources: vec![source("USB", "usb", false), source("Network", "share", true)],
		};
		let free_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let port = free_port.local_addr().unwrap().port();
		drop(free_port);
		let (requests, received) = channel();
		let (publish, updates) = channel();
		let harness = Harness {
			folder: folder.clone(),
			requests,
			updates,
		};
		harness.setCards(&["Audio"]);
		let worker = Worker::new(
			config,
			folder.join("asound"),
			port,
			|_| Output::Silent,
			move |update| {
				let _ = publish.send(update);
			},
		);
		let thread = thread::spawn(move || worker.run(received));
		let hasSongs = |count| move |update: &Update| matches!(update, Update::Genres(genres) if genres.first().is_some_and(|all| all.song_count == count));
		harness.waitFor("songs from both", hasSongs(12));

		harness.requests.send(Request::Play(Selection::All)).unwrap();
		while !isInSource(
			&harness.waitForSong("any song", |playing| playing.is_playing).file,
			"USB",
		) {
			harness.requests.send(Request::Next).unwrap();
		}
		fs::rename(folder.join("share"), folder.join("off")).unwrap();
		harness.waitFor("songs from the drive", hasSongs(6));
		harness.waitForSong("music from the drive", |playing| {
			playing.is_playing && isInSource(&playing.file, "USB")
		});
		let isUnreachable =
			|update: &Update| matches!(update, Update::Notice(notice) if notice.contains("not reachable"));
		harness.waitFor("a notice about the share", isUnreachable);

		fs::rename(folder.join("off"), folder.join("share")).unwrap();
		harness.waitFor("songs from both again", hasSongs(12));
		let is_remembered = !harness
			.updates
			.try_iter()
			.any(|update| matches!(update, Update::Genres(genres) if genres[0].song_count != 12));
		assert!(is_remembered, "the songs of the share should come back all at once");
		harness.requests.send(Request::Play(Selection::All)).unwrap();
		while !isInSource(
			&harness.waitForSong("any song", |playing| playing.is_playing).file,
			"Network",
		) {
			harness.requests.send(Request::Next).unwrap();
		}
		harness.waitForSong("the source of the song", |playing| {
			playing.source == SongSource::Network
		});
		fs::rename(folder.join("share"), folder.join("off")).unwrap();
		harness.waitFor("songs from the drive again", hasSongs(6));
		// MPD has the short test song in memory, so it would first play on to its end
		let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
		stream.write_all(b"seekcur 19\nclose\n").unwrap();
		stream.read_to_end(&mut Vec::new()).unwrap();
		harness.waitForSong("the next song from the drive", |playing| {
			playing.is_playing && isInSource(&playing.file, "USB")
		});
		harness.waitFor("a notice each time the share is lost", isUnreachable);
		let next = harness.waitFor("the end of the notice", |update| matches!(update, Update::Notice(_)));
		assert!(
			matches!(&next, Update::Notice(notice) if notice.is_empty()),
			"MPD still has an error about the lost song"
		);

		harness.requests.send(Request::Quit).unwrap();
		thread.join().unwrap();
		fs::remove_dir_all(&folder).unwrap();
	}

	#[test]
	#[ignore = "needs mpd and ffmpeg"]
	fn playsMusicWithRealMpd() {
		let folder = std::env::temp_dir().join(format!("hi-pi-worker-{}", std::process::id()));
		let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/test-songs.sh");
		assert!(Command::new("sh")
			.arg(script)
			.arg(folder.join("usb"))
			.status()
			.unwrap()
			.success());
		fs::create_dir_all(folder.join("data")).unwrap();
		fs::create_dir_all(folder.join("asound")).unwrap();
		let config = Config {
			rotation: 0,
			sleep_minutes: 0,
			brightness: 100,
			dim_brightness: 15,
			airplay_name: "Test".into(),
			web_port: None,
			data_dir: folder.join("data"),
			dacs: vec![Dac {
				id: "Audio".into(),
				name: Some("Fosi".into()),
				level: None,
				has_pops: false,
			}],
			sources: vec![Source {
				name: "USB".into(),
				path: folder.join("usb"),
				is_network: false,
			}],
		};
		let (requests, received) = channel();
		let (publish, updates) = channel();
		let harness = Harness {
			folder: folder.clone(),
			requests,
			updates,
		};
		harness.setCards(&["PS100", "Audio"]);
		fs::write(folder.join("data/mpd.db"), "info_begin\nformat: 2\nmpd_ver").unwrap();
		fs::write(folder.join("data/dac"), "").unwrap();
		let receiver = folder.join("receiver.sh");
		fs::write(&receiver, RECEIVER).unwrap();
		fs::set_permissions(&receiver, fs::Permissions::from_mode(0o755)).unwrap();
		let mut worker = Worker::new(
			config,
			folder.join("asound"),
			TEST_PORT,
			|_| Output::Silent,
			move |update| {
				let _ = publish.send(update);
			},
		);
		worker.airplay_program = receiver;
		let thread = thread::spawn(move || worker.run(received));

		let Update::Genres(genres) = harness.waitFor(
			"genres",
			|update| matches!(update, Update::Genres(genres) if genres.first().is_some_and(|all| all.song_count == 6)),
		) else {
			unreachable!()
		};
		let titles: Vec<_> = genres
			.iter()
			.map(|genre| (genre.selection.title(), genre.song_count))
			.collect();
		assert_eq!(
			titles,
			[
				("All Music", 6),
				("Drum & Bass", 1),
				("Electronic", 1),
				("Jazz", 2),
				("Rock \"n\" Roll", 1),
				("Unsorted", 1)
			]
		);

		harness.waitFor(
			"Favourites before it has songs",
			|update| matches!(update, Update::Playlists(playlists) if playlists[0].name == FAVOURITES),
		);
		let Update::Artists(artists) = harness.waitFor("artists", |update| matches!(update, Update::Artists(_))) else {
			unreachable!()
		};
		let names: Vec<_> = artists
			.iter()
			.map(|artist| (artist.selection.title(), artist.song_count))
			.collect();
		assert_eq!(
			names,
			[("Low Pass Filter", 1), ("Someone", 1), ("The Sines", 3), ("Unknown", 1)]
		);
		let tones = Selection::Album {
			title: "Tones".into(),
			artist: "The Sines".into(),
		};
		harness.waitFor(
			"albums",
			|update| matches!(update, Update::Albums(albums) if *albums == [tones.clone()]),
		);

		harness.requests.send(Request::Play(tones)).unwrap();
		harness.waitForSong("track 1", |playing| {
			playing.title == "Green Tone"
				&& playing.album == "Tones"
				&& playing.source == SongSource::Drive
				&& playing.is_playing
		});
		harness.requests.send(Request::Next).unwrap();
		harness.waitForSong("track 2", |playing| playing.title == "Blue Tone");
		harness
			.requests
			.send(Request::Play(Selection::Artist("The Sines".into())))
			.unwrap();
		harness.waitFor(
			"the other songs of the artist",
			|update| matches!(update, Update::Upcoming(songs) if songs.len() == 2),
		);

		let searchWith = |text: &str, allows_typos: bool| {
			let (reply, found) = channel();
			let request = Request::Search {
				text: text.to_string(),
				allows_typos,
				reply,
			};
			harness.requests.send(request).unwrap();
			found.recv_timeout(Duration::from_secs(5)).unwrap()
		};
		let search = |text: &str| searchWith(text, false).songs;
		assert!(search(" ").is_empty());
		assert!(search("\"nothing\" like (this").is_empty());
		assert_eq!(search("sines tone").len(), 3);
		assert_eq!(search("electronic")[0].title, "Opus Tone");
		assert!(search("sinse").is_empty());
		let similar = searchWith("sinse", true);
		assert_eq!(similar.songs.len(), 3);
		assert!(!similar.has_more);
		let found = search("BLUE sines");
		assert_eq!(found[0].title, "Blue Tone");
		harness.requests.send(Request::PlayFile(found[0].file.clone())).unwrap();
		harness.waitForSong("the found song", |playing| {
			playing.file == found[0].file && playing.selection == Some(Selection::All) && playing.is_playing
		});
		harness.waitFor(
			"all other songs after it",
			|update| matches!(update, Update::Upcoming(songs) if songs.len() == 5),
		);

		let favourite = harness.waitForSong("a song to keep", |playing| playing.is_playing);
		let countFavourites = |update: &Update| match update {
			Update::Genres(genres) => genres
				.iter()
				.find(|genre| genre.selection == Selection::Favourites)
				.map(|genre| genre.song_count),
			_ => None,
		};
		harness.requests.send(Request::ToggleFavourite).unwrap();
		harness.waitFor("one favourite", |update| countFavourites(update) == Some(1));
		harness.waitForSong("a full heart", |playing| {
			playing.is_favourite && playing.file == favourite.file
		});
		let saved = loadPlaylists(&folder.join("data/playlists"));
		assert_eq!(saved[0].name, FAVOURITES);
		assert_eq!(saved[0].songs[0].file, favourite.file);
		assert_eq!(saved[0].songs[0].title, favourite.title);
		assert!(saved[0].songs[0].seconds > 0);
		harness.requests.send(Request::Play(Selection::Favourites)).unwrap();
		harness.waitForSong("only the favourite", |playing| {
			playing.selection == Some(Selection::Favourites) && playing.file == favourite.file && playing.is_playing
		});
		harness.requests.send(Request::ToggleFavourite).unwrap();
		harness.waitFor("no favourites", |update| {
			matches!(update, Update::Genres(_)) && countFavourites(update).is_none()
		});
		harness.waitForSong("an empty heart", |playing| !playing.is_favourite);

		let change = |name: &str, change| {
			let (reply, result) = channel();
			let name = name.to_string();
			harness
				.requests
				.send(Request::ChangePlaylist { name, change, reply })
				.unwrap();
			result.recv_timeout(Duration::from_secs(5)).unwrap()
		};
		use PlaylistChange::{Add, Create, Delete, Move, Remove, Rename, Restore};
		let song = found[0].file.clone();
		let others = search("sines tone");
		let mut others = others
			.iter()
			.map(|other| other.file.clone())
			.filter(|file| *file != song);
		let (second, third) = (others.next().unwrap(), others.next().unwrap());
		let expectFiles = |name: &str, files: &[&String]| {
			harness.waitFor("the songs of the playlist", |update| {
				let Update::Playlists(playlists) = update else {
					return false;
				};
				let playlist = playlists.iter().find(|playlist| playlist.name == name);
				playlist.is_some_and(|playlist| playlist.songs.iter().map(|song| &song.file).eq(files.iter().copied()))
			});
			let saved = loadPlaylists(&folder.join("data/playlists"));
			let saved = saved.iter().find(|playlist| playlist.name == name).unwrap();
			assert!(saved.songs.iter().map(|song| &song.file).eq(files.iter().copied()));
		};
		let add = |file: &str| Add { file: file.into() };
		let remove = |file: &str| Remove { file: file.into() };
		let restore = |file: &str| Restore { file: file.into() };
		let moveTo = |file: &str, position| Move {
			file: file.into(),
			position,
		};
		let rename = |name: &str| Rename { new_name: name.into() };
		let create = || Create {
			file: Some(song.clone()),
		};
		assert_eq!(change("AC/DC", create()).unwrap(), "AC-DC");
		change("AC-DC", add(&second)).unwrap();
		change("AC-DC", add(&third)).unwrap();
		expectFiles("AC-DC", &[&song, &second, &third]);
		change("AC-DC", remove(&second)).unwrap();
		expectFiles("AC-DC", &[&song, &third]);
		for (name, wrong, problem) in [
			("ac-dc", create(), "already a playlist"),
			("favourites", create(), "already a playlist"),
			(" ", create(), "Type a name"),
			("AC-DC", add(&third), "already in"),
			("AC-DC", add("USB/gone.mp3"), "not there"),
			("AC-DC", remove(&second), "not in"),
			("AC-DC", moveTo(&second, 0), "not in"),
			("AC-DC", restore(&third), "too late"),
			("Favourites", restore(&second), "too late"),
			("AC-DC", rename("favourites"), "already a playlist"),
			("AC-DC", rename(" "), "Type a name"),
			("Favourites", rename("Other"), "cannot be"),
			("Favourites", Delete, "cannot be"),
			("gone", add(&song), "gone is not there"),
			("../dac", Delete, "not there"),
		] {
			let label = format!("{name} {wrong:?}");
			assert!(change(name, wrong).unwrap_err().contains(problem), "{label}");
		}
		change("AC-DC", restore(&second)).unwrap();
		expectFiles("AC-DC", &[&song, &second, &third]);
		assert!(change("AC-DC", restore(&second)).unwrap_err().contains("too late"));
		change("AC-DC", moveTo(&song, 1)).unwrap();
		expectFiles("AC-DC", &[&second, &song, &third]);
		change("AC-DC", moveTo(&second, 99)).unwrap();
		expectFiles("AC-DC", &[&song, &third, &second]);

		assert_eq!(change("Empty", Create { file: None }).unwrap(), "Empty");
		expectFiles("Empty", &[]);
		change("Empty", Delete).unwrap();
		harness.waitFor("the playlist to go", |update| {
			let Update::Playlists(playlists) = update else {
				return false;
			};
			playlists
				.iter()
				.map(|playlist| playlist.name.as_str())
				.eq(["AC-DC", FAVOURITES])
		});
		assert!(!folder.join("data/playlists/Empty.m3u").exists());

		let list = Selection::Playlist("AC-DC".into());
		let playInOrder = |file: Option<&String>| {
			let request = Request::PlayInOrder {
				selection: list.clone(),
				file: file.cloned(),
			};
			harness.requests.send(request).unwrap();
		};
		let expectNext = |file: &String, next: &[&String]| {
			harness.waitForSong("a song of the playlist", |playing| {
				playing.file == *file && playing.selection.as_ref() == Some(&list) && playing.is_playing
			});
			let titles: Vec<_> = next
				.iter()
				.map(|file| {
					search("sines")
						.into_iter()
						.find(|song| song.file == **file)
						.unwrap()
						.title
				})
				.collect();
			harness.waitFor(
				"the songs after it",
				|update| matches!(update, Update::Upcoming(songs) if songs.iter().map(|song| &song.title).eq(titles.iter())),
			);
		};
		playInOrder(None);
		expectNext(&song, &[&third, &second]);
		playInOrder(Some(&third));
		expectNext(&third, &[&second, &song]);
		assert_eq!(change("AC-DC", rename("ac-dc")).unwrap(), "ac-dc");
		harness.waitForSong("the new name", |playing| {
			playing.selection == Some(Selection::Playlist("ac-dc".into()))
		});
		change("ac-dc", rename("AC-DC")).unwrap();
		let party = Selection::Playlist("AC-DC".into());
		harness
			.requests
			.send(Request::Play(Selection::Playlist("gone".into())))
			.unwrap();
		harness.requests.send(Request::Play(party.clone())).unwrap();
		harness.waitForSong("the playlist to start", |playing| {
			playing.selection.as_ref() == Some(&party) && playing.is_playing
		});

		for (selection, title) in [
			(Selection::Genre("Rock \"n\" Roll".into()), "Quoted"),
			(Selection::Unsorted, "No Genre Here"),
		] {
			harness.requests.send(Request::Play(selection)).unwrap();
			harness.waitForSong(title, |playing| playing.title == title && playing.is_playing);
			harness.waitFor(
				"cover",
				|update| matches!(update, Update::Cover(cover) if cover.starts_with(&[0xff, 0xd8])),
			);
		}

		harness
			.requests
			.send(Request::SetScreenSwitch(ScreenSwitch::HomeScreen, true))
			.unwrap();
		harness.waitFor("the home screen", |update| {
			*update == Update::ScreenSwitch(ScreenSwitch::HomeScreen, true)
		});
		assert!(ScreenSwitch::HomeScreen.read(&harness.folder.join("data")));

		harness.requests.send(Request::Play(Selection::All)).unwrap();
		let Update::Upcoming(songs) = harness.waitFor(
			"upcoming songs",
			|update| matches!(update, Update::Upcoming(songs) if songs.len() == 5),
		) else {
			unreachable!()
		};
		let thumbnails = Thumbnails::new(TEST_PORT, &folder.join("data"));
		let findCover = |file: &str| thumbnails.find(&Subject::Song { file: file.into() });
		let countCovers = || fs::read_dir(folder.join("data/covers")).unwrap().count();
		let cover = findCover("USB/one.mp3").unwrap();
		assert_eq!(image::load_from_memory(&cover).unwrap().width(), 96);
		assert_eq!(findCover("USB/two.mp3"), Some(cover.clone()));
		assert_eq!(countCovers(), 1);
		let album = |artist: &str| Subject::Album {
			album: "Tones".into(),
			artist: artist.into(),
		};
		assert_eq!(thumbnails.find(&album("The Sines")), Some(cover.clone()));
		assert_eq!(thumbnails.find(&album("Someone")), None);
		assert!(findCover("USB/three.m4a").is_some_and(|other| other != cover));
		assert_eq!(countCovers(), 2);
		for file in ["USB/six.opus", "USB/gone.mp3", "USB", "", "../data/dac"] {
			assert_eq!(findCover(file), None, "{file}");
		}
		let findIcon = |files: &[&str]| {
			let song = |file: &&str| SavedSong {
				file: file.to_string(),
				..Default::default()
			};
			let playlist = Playlist {
				name: "Icon".into(),
				songs: files.iter().map(song).collect(),
			};
			let playlists = folder.join("data/playlists");
			savePlaylist(&playlists, &playlist).unwrap();
			let icon = thumbnails.find(&Subject::Playlist {
				playlist: "Icon".into(),
			});
			deletePlaylist(&playlists, "Icon").unwrap();
			icon
		};
		let pattern = findIcon(&[]);
		assert!(pattern.is_some() && pattern != Some(cover.clone()));
		assert_eq!(findIcon(&["USB/six.opus"]), pattern);
		assert_eq!(
			findIcon(&["USB/six.opus", "USB/one.mp3", "USB/three.m4a"]),
			Some(cover.clone())
		);
		let unknown = Subject::Playlist {
			playlist: "../dac".into(),
		};
		assert_eq!(thumbnails.find(&unknown), None);
		for entry in fs::read_dir(folder.join("data/covers")).unwrap() {
			fs::write(entry.unwrap().path(), "").unwrap();
		}
		assert_eq!(findCover("USB/one.mp3"), Some(cover));

		let changeQueue = |change| {
			let (reply, result) = channel();
			harness.requests.send(Request::ChangeQueue { change, reply }).unwrap();
			result.recv_timeout(Duration::from_secs(5)).unwrap()
		};
		let ids: Vec<_> = songs.iter().map(|song| song.id.as_str()).collect();
		let moveAfter = |id: &str, after: Option<&str>| {
			changeQueue(QueueChange::Move {
				id: id.into(),
				after: after.map(str::to_string),
			})
		};
		let unqueue = |id: &str| changeQueue(QueueChange::Remove { id: id.into() });
		let requeue = |id: &str| changeQueue(QueueChange::Restore { id: id.into() });
		let expectQueue = |ids: &[&str]| {
			harness.waitFor("the changed queue", |update| {
				matches!(update, Update::Upcoming(songs) if songs.iter().map(|song| song.id.as_str()).eq(ids.iter().copied()))
			});
		};
		assert!(songs.iter().all(|song| song.seconds == 20));
		moveAfter(ids[3], None).unwrap();
		expectQueue(&[ids[3], ids[0], ids[1], ids[2], ids[4]]);
		moveAfter(ids[3], Some(ids[2])).unwrap();
		expectQueue(&ids);
		unqueue(ids[2]).unwrap();
		expectQueue(&[ids[0], ids[1], ids[3], ids[4]]);
		assert!(unqueue(ids[2]).unwrap_err().contains("not in the list"));
		assert!(moveAfter(ids[2], None).unwrap_err().contains("not in the list"));
		assert!(requeue(ids[1]).unwrap_err().contains("too late"));
		let again = requeue(ids[2]).unwrap();
		expectQueue(&[ids[0], ids[1], &again, ids[3], ids[4]]);
		assert!(requeue(ids[2]).unwrap_err().contains("too late"));

		harness.requests.send(Request::PlaySong(ids[3].into())).unwrap();
		let Update::Upcoming(after) = harness.waitFor(
			"the list to continue from the start",
			|update| matches!(update, Update::Upcoming(songs) if songs.len() == 5 && songs[0].id == ids[4]),
		) else {
			unreachable!()
		};
		let first = after[1].id.as_str();
		assert!(unqueue(ids[3]).unwrap_err().contains("playing now"));
		moveAfter(&again, Some(ids[4])).unwrap();
		expectQueue(&[ids[4], &again, first, ids[0], ids[1]]);
		moveAfter(ids[4], Some(first)).unwrap();
		expectQueue(&[&again, first, ids[4], ids[0], ids[1]]);
		unqueue(first).unwrap();
		let first = requeue(first).unwrap();
		expectQueue(&[&again, &first, ids[4], ids[0], ids[1]]);
		unqueue(&first).unwrap();
		unqueue(&again).unwrap();
		expectQueue(&[ids[4], ids[0], ids[1]]);
		assert!(requeue(&first).unwrap_err().contains("too late"));

		harness.requests.send(Request::Play(Selection::All)).unwrap();
		let Update::Upcoming(songs) = harness.waitFor(
			"a full queue",
			|update| matches!(update, Update::Upcoming(songs) if songs.len() == 5),
		) else {
			unreachable!()
		};
		assert!(requeue(&again).unwrap_err().contains("too late"));
		for index in [3, 2] {
			harness
				.requests
				.send(Request::PlaySong(songs[index].id.clone()))
				.unwrap();
		}
		for index in [3, 2] {
			harness.waitForSong("the name of each picked song", |playing| {
				playing.title == songs[index].title
			});
			harness.waitFor(
				"the songs after it",
				|update| matches!(update, Update::Upcoming(after) if after.starts_with(&songs[index + 1..])),
			);
		}
		harness.waitForSong("only the last picked song to play", |playing| {
			playing.title == songs[2].title && playing.is_playing && playing.elapsed >= 1
		});

		harness.requests.send(Request::Play(Selection::All)).unwrap();
		let Update::Upcoming(songs) = harness.waitFor(
			"a new queue",
			|update| matches!(update, Update::Upcoming(songs) if songs.len() == 5),
		) else {
			unreachable!()
		};
		for request in [Request::Next, Request::Next, Request::Next, Request::Previous] {
			harness.requests.send(request).unwrap();
		}
		for index in [0, 1, 2, 1] {
			harness.waitForSong("the name of each skipped song", |playing| {
				playing.title == songs[index].title
			});
			harness.waitFor(
				"the songs after each skipped song",
				|update| matches!(update, Update::Upcoming(after) if after[0] == songs[index + 1]),
			);
		}
		harness.waitForSong("only the last one to play", |playing| {
			playing.title == songs[1].title && playing.is_playing && playing.elapsed >= 1
		});

		harness
			.requests
			.send(Request::Play(Selection::Genre("Jazz".into())))
			.unwrap();
		let first = harness.waitForSong("Jazz", |playing| {
			playing.selection == Some(Selection::Genre("Jazz".into())) && playing.is_playing
		});
		harness.requests.send(Request::Next).unwrap();
		let second = harness.waitForSong("next", |playing| playing.file != first.file);
		harness.requests.send(Request::Previous).unwrap();
		harness.waitForSong("previous", |playing| playing.file == first.file);
		assert_ne!(first.file, second.file);

		harness.requests.send(Request::TogglePlay).unwrap();
		harness.waitForSong("pause", |playing| !playing.is_playing);
		harness.requests.send(Request::TogglePlay).unwrap();
		harness.waitForSong("resume", |playing| playing.is_playing);

		harness.waitForSong("some progress", |playing| playing.elapsed >= 2);
		fs::rename(folder.join("usb"), folder.join("unplugged")).unwrap();
		harness.waitFor(
			"dropout notice",
			|update| matches!(update, Update::Notice(notice) if notice.contains("disconnected")),
		);
		harness.stopMpd();
		harness.waitForSong("the dropout", |playing| !playing.is_playing);
		fs::rename(folder.join("unplugged"), folder.join("usb")).unwrap();
		harness.waitForSong("music after the dropout", |playing| {
			playing.is_playing && playing.file == first.file && playing.elapsed >= 2
		});

		harness.requests.send(Request::PickDac("PS100".into())).unwrap();
		harness.waitFor(
			"DAC switch",
			|update| matches!(update, Update::Dacs { current: Some(id), .. } if id == "PS100"),
		);
		harness.waitForSong("music after the switch", |playing| {
			playing.is_playing && playing.file == first.file
		});

		harness.setCards(&["Audio"]);
		harness.waitFor(
			"fallback DAC",
			|update| matches!(update, Update::Dacs { current: Some(id), .. } if id == "Audio"),
		);
		harness.waitForSong("silence after unplugging", |playing| !playing.is_playing);
		harness.setCards(&[]);
		harness.waitFor(
			"no DAC notice",
			|update| matches!(update, Update::Notice(notice) if notice.contains("No DAC")),
		);
		harness.setCards(&["Audio"]);
		harness.waitFor(
			"DAC notice to clear",
			|update| matches!(update, Update::Notice(notice) if notice.is_empty()),
		);

		fs::rename(folder.join("usb"), folder.join("unplugged")).unwrap();
		harness.waitFor(
			"empty library",
			|update| matches!(update, Update::Genres(genres) if genres.is_empty()),
		);
		assert!(search("blue").is_empty());
		fs::rename(folder.join("unplugged"), folder.join("usb")).unwrap();
		harness.waitFor(
			"library to return",
			|update| matches!(update, Update::Genres(genres) if genres.len() == 6),
		);

		fs::copy(folder.join("usb/one.mp3"), folder.join("usb/seven.mp3")).unwrap();
		fs::write(folder.join("data/rescan"), "").unwrap();
		harness.waitFor(
			"the copied song",
			|update| matches!(update, Update::Genres(genres) if genres[0].song_count == 7),
		);
		assert_eq!(search("blue tone").len(), 2);

		harness.requests.send(Request::Play(Selection::All)).unwrap();
		harness.waitForSong("local music", |playing| playing.is_playing);
		for request in [Request::Play(Selection::All), Request::StopAirPlay] {
			pauseMusic(TEST_PORT, &folder.join("asound"));
			fs::write(folder.join("data/airplay-begins"), "").unwrap();
			harness.waitForSong("AirPlay to take over", |playing| {
				playing.is_airplay && playing.is_playing && playing.title == "Song"
			});
			harness.waitFor("its cover", |update| *update == Update::Cover(b"jpeg".to_vec()));
			let is_local = matches!(request, Request::Play(_));
			harness.requests.send(request).unwrap();
			harness.waitForSong("AirPlay to stop", |playing| {
				!playing.is_airplay && playing.is_playing == is_local && !playing.file.is_empty()
			});
		}

		harness.requests.send(Request::Quit).unwrap();
		thread.join().unwrap();
		fs::remove_dir_all(&folder).unwrap();
	}
}
