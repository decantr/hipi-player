mod airplay;
mod backlight;
mod config;
mod cover;
mod dac;
#[cfg(target_os = "linux")]
mod display;
mod mpd;
mod playlists;
mod search;
mod settings;
mod sources;
mod tailscale;
mod thumbnails;
mod web;
mod worker;

use backlight::setBacklight;
use dac::Card;
use mpd::Output;
use playlists::FAVOURITES;
use settings::{readSetting, saveSetting, ScreenSwitch};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread;
use thumbnails::{Subject, Thumbnails};
use web::SharedState;
use worker::{Group, Request, Selection, SongSource, Update, Worker};

slint::include_modules!();

const MPD_PORT: u16 = 6600;
const BACKLIGHTS: &str = "/sys/class/backlight";
const COVERS_AHEAD: usize = 60;
const FLIP_SETTING: &str = "flip-screen";

fn main() -> Result<(), Box<dyn std::error::Error>> {
	if airplay::isPauseCommand(std::env::args().nth(1).as_deref()) {
		airplay::pauseMusic(MPD_PORT, &asoundDir());
		return Ok(());
	}
	let path = std::env::args().nth(1).unwrap_or("/etc/hi-pi/config.toml".into());
	let config = config::loadConfig(Path::new(&path))?;
	let rotation = chooseRotation(config.rotation, isFlipped(&config.data_dir));
	if rotation != 0 {
		std::env::set_var("SLINT_KMS_ROTATION", rotation.to_string());
	}

	let app = App::new()?;
	let (requests, received) = channel();
	connectCallbacks(&app, requests.clone());
	connectScreen(&app, &config);

	let thumbnails = Arc::new(Thumbnails::new(MPD_PORT, &config.data_dir));
	let subjects = connectCovers(&app);
	let cover_app = app.as_weak();
	let cover_source = thumbnails.clone();
	thread::spawn(move || {
		let find = |subject: &Subject| cover_source.find(subject);
		loadCovers(&subjects, find, |subject, cover| {
			let _ = cover_app.upgrade_in_event_loop(move |app| showCover(&app, &subject, cover));
		});
	});

	let state = Arc::new(SharedState::new());
	if let Some(port) = config.web_port {
		// This also takes IPv4
		let address = (Ipv6Addr::UNSPECIFIED, port).into();
		if let Err(error) = web::startServer(address, state.clone(), thumbnails, requests.clone()) {
			eprintln!("!! the web page is off, could not open port {port}: {error}");
		}
	}

	let weak_app = app.as_weak();
	let worker = Worker::new(config, asoundDir(), MPD_PORT, chooseOutput, move |update| {
		state.record(&update);
		let cover = match &update {
			Update::Cover(data) => cover::decodeCover(data),
			_ => None,
		};
		let _ = weak_app.upgrade_in_event_loop(move |app| showUpdate(&app, update, cover));
	});
	let thread = thread::spawn(move || worker.run(received));

	app.run()?;
	let _ = requests.send(Request::Quit);
	thread.join().map_err(|_| "the player thread failed")?;
	Ok(())
}

fn isFlipped(data_dir: &Path) -> bool {
	readSetting(data_dir, FLIP_SETTING).as_deref() == Some("on")
}

fn chooseRotation(rotation: u16, is_flipped: bool) -> u16 {
	if is_flipped {
		(rotation + 180) % 360
	} else {
		rotation
	}
}

fn asoundDir() -> PathBuf {
	std::env::var_os("HI_PI_ASOUND").map_or("/proc/asound".into(), PathBuf::from)
}

#[cfg(target_os = "macos")]
fn chooseOutput(_: &Card) -> Output {
	Output::Mac
}

#[cfg(not(target_os = "macos"))]
fn chooseOutput(card: &Card) -> Output {
	Output::Alsa {
		card: card.id.clone(),
		has_pops: card.has_pops,
	}
}

fn connectCallbacks(app: &App, requests: std::sync::mpsc::Sender<Request>) {
	let sender = |build: fn() -> Request| {
		let requests = requests.clone();
		move || {
			let _ = requests.send(build());
		}
	};
	app.on_toggle_play(sender(|| Request::TogglePlay));
	app.on_toggle_favourite(sender(|| Request::ToggleFavourite));
	app.on_next(sender(|| Request::Next));
	app.on_previous(sender(|| Request::Previous));
	app.on_stop_airplay(sender(|| Request::StopAirPlay));
	app.on_rescan(sender(|| Request::Rescan));
	let play_requests = requests.clone();
	app.on_play_music(move |item| {
		let selection = match item.kind {
			MusicKind::All => Selection::All,
			MusicKind::Favourites => Selection::Favourites,
			MusicKind::Unsorted => Selection::Unsorted,
			MusicKind::Playlist => Selection::Playlist(item.name.into()),
			MusicKind::Genre => Selection::Genre(item.name.into()),
			MusicKind::Artist => Selection::Artist(item.name.into()),
			MusicKind::Album => Selection::Album {
				title: item.name.into(),
				artist: item.artist.into(),
			},
		};
		let _ = play_requests.send(Request::Play(selection));
	});
	let song_requests = requests.clone();
	app.on_play_song(move |id| {
		let _ = song_requests.send(Request::PlaySong(id.into()));
	});
	for switch in ScreenSwitch::ALL {
		let requests = requests.clone();
		let change = move |is_on| {
			let _ = requests.send(Request::SetScreenSwitch(switch, is_on));
		};
		match switch {
			ScreenSwitch::StatusBar => app.on_status_bar_changed(change),
			ScreenSwitch::HomeScreen => app.on_home_changed(change),
		}
	}
	app.on_pick_dac(move |id| {
		let _ = requests.send(Request::PickDac(id.into()));
	});
}

// Covers load only while their list is open, so that starting music does not wait for them
fn connectCovers(app: &App) -> Receiver<Vec<Subject>> {
	let (sender, subjects) = channel();
	let weak_app = app.as_weak();
	app.on_load_covers(move || {
		let _ = sender.send(findMissingCovers(&weak_app.unwrap()));
	});
	subjects
}

fn findMissingCovers(app: &App) -> Vec<Subject> {
	let is_at_home = app.get_uses_home() && app.get_is_at_home();
	match app.get_page() {
		Page::Upcoming => {
			let songs = app.get_upcoming();
			let missing = songs.iter().filter(|song| !song.has_cover);
			missing.map(|song| Subject::Song { file: song.file.into() }).collect()
		}
		Page::Music if !is_at_home => {
			let items = match app.get_tab() {
				MusicTab::Albums => app.get_albums(),
				MusicTab::Playlists => app.get_playlists(),
				_ => return Vec::new(),
			};
			let shown = app.global::<ShownTiles>();
			let first = shown.get_first() as usize;
			let end = first + shown.get_count() as usize;
			// A cover that arrives while its tile is on the screen draws the tile again, which makes scrolling lag
			let nearby = (end..end + COVERS_AHEAD).chain(first.saturating_sub(COVERS_AHEAD)..first);
			let missing = (first..end)
				.chain(nearby)
				.filter_map(|row| items.row_data(row))
				.filter(|item| !item.has_cover);
			missing.map(|item| buildSubject(&item)).collect()
		}
		_ => Vec::new(),
	}
}

fn buildSubject(item: &MusicItem) -> Subject {
	let name = item.name.to_string();
	if item.kind == MusicKind::Playlist {
		return Subject::Playlist { playlist: name };
	}
	Subject::Album {
		album: name,
		artist: item.artist.to_string(),
	}
}

fn loadCovers(
	subjects: &Receiver<Vec<Subject>>,
	find: impl Fn(&Subject) -> Option<Vec<u8>>,
	show: impl Fn(Subject, cover::Pixels),
) {
	let mut waiting = Vec::new().into_iter();
	loop {
		if let Some(newest) = subjects.try_iter().last() {
			waiting = newest.into_iter();
		}
		let Some(subject) = waiting.next() else {
			match subjects.recv() {
				Ok(newest) => waiting = newest.into_iter(),
				Err(_) => return,
			}
			continue;
		};
		if let Some(cover) = find(&subject).and_then(|data| cover::decodeCover(&data)) {
			show(subject, cover);
		}
	}
}

fn showCover(app: &App, subject: &Subject, cover: cover::Pixels) {
	let cover = Image::from_rgb8(cover);
	let items = match subject {
		Subject::Song { file } => {
			let songs = app.get_upcoming();
			for (row, mut song) in songs.iter().enumerate().filter(|(_, song)| song.file == file) {
				song.cover = cover.clone();
				song.has_cover = true;
				songs.set_row_data(row, song);
			}
			return;
		}
		Subject::Album { .. } => app.get_albums(),
		Subject::Playlist { .. } => app.get_playlists(),
	};
	let found = items
		.iter()
		.enumerate()
		.find(|(_, item)| buildSubject(item) == *subject);
	if let Some((row, mut item)) = found {
		item.cover = cover;
		item.has_cover = true;
		items.set_row_data(row, item);
	}
}

fn connectScreen(app: &App, config: &config::Config) {
	// The app may have stopped while the screen was asleep
	let (brightness, dim_brightness) = (config.brightness, config.dim_brightness);
	setBacklight(Path::new(BACKLIGHTS), brightness);
	app.set_sleep_after(i64::from(config.sleep_minutes) * 60_000);
	app.on_set_dim(move |is_dim| {
		setBacklight(Path::new(BACKLIGHTS), if is_dim { dim_brightness } else { brightness });
	});
	app.on_set_screen_power(move |is_on| {
		#[cfg(target_os = "linux")]
		display::setDisplayPower(is_on);
		setBacklight(Path::new(BACKLIGHTS), if is_on { brightness } else { 0 });
	});

	app.set_shows_status_bar(ScreenSwitch::StatusBar.read(&config.data_dir));
	app.set_uses_home(ScreenSwitch::HomeScreen.read(&config.data_dir));

	let data_dir = config.data_dir.clone();
	app.on_flip_screen(move || {
		let value = if isFlipped(&data_dir) { "off" } else { "on" };
		match saveSetting(&data_dir, FLIP_SETTING, value) {
			// Slint reads the rotation only at the start, and systemd starts the player again
			Ok(()) => {
				let _ = slint::quit_event_loop();
			}
			Err(error) => eprintln!("!! could not save the screen direction: {error}"),
		}
	});
}

fn showUpdate(app: &App, update: Update, cover: Option<cover::Pixels>) {
	match update {
		Update::Genres(groups) => {
			let countSongs = |selection: Selection| {
				let group = groups.iter().find(|group| group.selection == selection);
				group.map_or(0, |group| group.song_count as i32)
			};
			app.set_all_music_count(countSongs(Selection::All));
			app.set_favourites_count(countSongs(Selection::Favourites));
			let isShortcut = |group: &Group| matches!(group.selection, Selection::All | Selection::Favourites);
			let genres: Vec<_> = groups.iter().filter(|group| !isShortcut(group)).cloned().collect();
			app.set_genres(buildGroups(&genres));
		}
		Update::Artists(artists) => app.set_artists(buildGroups(&artists)),
		Update::Albums(albums) => {
			app.set_albums(ModelRc::new(VecModel::from_iter(albums.iter().map(buildMusicItem))));
		}
		Update::Playlists(playlists) => {
			let groups: Vec<_> = playlists
				.into_iter()
				.filter(|playlist| playlist.name != FAVOURITES)
				.map(|playlist| Group {
					selection: Selection::Playlist(playlist.name),
					song_count: playlist.song_count,
				})
				.collect();
			app.set_playlists(buildGroups(&groups));
		}
		Update::Playing(playing) => {
			app.set_has_song(!playing.file.is_empty());
			if app.get_song_file() != playing.file {
				app.set_is_cover_old(true);
				app.set_song_file(playing.file.into());
			}
			app.set_is_airplay(playing.is_airplay);
			app.set_is_favourite(playing.is_favourite);
			app.set_song_title(playing.title.into());
			app.set_song_artist(playing.artist.into());
			app.set_song_album(playing.album.into());
			app.set_has_source(playing.source != SongSource::None);
			app.set_is_network_song(playing.source == SongSource::Network);
			app.set_current_music(playing.selection.as_ref().map(buildMusicItem).unwrap_or_default());
			app.set_is_playing(playing.is_playing);
			app.set_elapsed(playing.elapsed as i32);
			app.set_duration(playing.duration as i32);
		}
		Update::Upcoming(songs) => {
			let shown = app.get_upcoming();
			app.set_upcoming(ModelRc::new(VecModel::from_iter(songs.into_iter().map(|song| {
				let known = shown.iter().find(|item| item.file == song.file).unwrap_or_default();
				UpcomingItem {
					id: song.id.into(),
					file: song.file.into(),
					cover: known.cover,
					has_cover: known.has_cover,
					title: song.title.into(),
					artist: song.artist.into(),
				}
			}))));
		}
		Update::Cover(_) => {
			app.set_is_cover_old(false);
			app.set_has_cover(cover.is_some());
			app.set_cover(cover.map(Image::from_rgb8).unwrap_or_default());
		}
		Update::Dacs { cards, current } => {
			app.set_dacs(ModelRc::new(VecModel::from_iter(cards.into_iter().map(|card| {
				DacItem {
					is_current: current.as_deref() == Some(&card.id),
					id: card.id.into(),
					name: card.name.into(),
				}
			}))));
		}
		Update::Switching(id) => app.set_switching_to(id.unwrap_or_default().into()),
		Update::Scanning(is_scanning) => app.set_is_scanning(is_scanning),
		Update::Notice(notice) => app.set_notice(notice.into()),
		Update::ScreenSwitch(ScreenSwitch::StatusBar, is_on) => app.set_shows_status_bar(is_on),
		Update::ScreenSwitch(ScreenSwitch::HomeScreen, is_on) => {
			if app.get_uses_home() != is_on {
				app.set_is_at_home(true);
			}
			app.set_uses_home(is_on);
		}
		Update::Status(status) => {
			app.set_clock(status.clock.into());
			app.set_uptime(status.uptime.into());
			app.set_dac_name(status.dac.into());
			app.set_sources(ModelRc::new(VecModel::from_iter(status.sources.into_iter().map(
				|source| SourceItem {
					is_network: source.is_network,
					is_available: source.is_available,
				},
			))));
			app.set_has_network(status.has_network);
			app.set_has_airplay(status.has_airplay);
			app.set_has_tailscale(status.has_tailscale);
		}
	}
}

fn buildGroups(groups: &[Group]) -> ModelRc<MusicItem> {
	ModelRc::new(VecModel::from_iter(groups.iter().map(|group| MusicItem {
		song_count: group.song_count as i32,
		..buildMusicItem(&group.selection)
	})))
}

fn buildMusicItem(selection: &Selection) -> MusicItem {
	let (kind, name, artist) = match selection {
		Selection::All => (MusicKind::All, "", ""),
		Selection::Favourites => (MusicKind::Favourites, "", ""),
		Selection::Unsorted => (MusicKind::Unsorted, "", ""),
		Selection::Playlist(name) => (MusicKind::Playlist, name.as_str(), ""),
		Selection::Genre(name) => (MusicKind::Genre, name.as_str(), ""),
		Selection::Artist(name) => (MusicKind::Artist, name.as_str(), ""),
		Selection::Album { title, artist } => (MusicKind::Album, title.as_str(), artist.as_str()),
	};
	MusicItem {
		kind,
		name: name.into(),
		artist: artist.into(),
		title: selection.title().into(),
		..Default::default()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
	use slint::platform::{update_timers_and_animations, Platform, PointerEventButton, WindowAdapter, WindowEvent};
	use std::cell::Cell;
	use std::rc::Rc;
	use std::time::Duration;

	struct TestPlatform {
		window: Rc<MinimalSoftwareWindow>,
		now: Rc<Cell<Duration>>,
	}

	impl Platform for TestPlatform {
		fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
			Ok(self.window.clone())
		}

		fn duration_since_start(&self) -> Duration {
			self.now.get()
		}
	}

	struct Screen {
		app: App,
		window: Rc<MinimalSoftwareWindow>,
		now: Rc<Cell<Duration>>,
	}

	impl Screen {
		fn new() -> Self {
			let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
			let now = Rc::new(Cell::new(Duration::ZERO));
			slint::platform::set_platform(Box::new(TestPlatform {
				window: window.clone(),
				now: now.clone(),
			}))
			.unwrap();
			let app = App::new().unwrap();
			app.show().unwrap();
			window.set_size(slint::PhysicalSize::new(640, 360));
			Screen { app, window, now }
		}

		fn wait(&self, time: Duration) {
			update_timers_and_animations();
			self.now.set(self.now.get() + time);
			update_timers_and_animations();
		}

		fn drag(&self, x: f32, from: f32, to: f32) {
			let button = PointerEventButton::Left;
			let at = |y| slint::LogicalPosition::new(x, y);
			self.window.dispatch_event(WindowEvent::PointerPressed {
				position: at(from),
				button,
			});
			for step in 1..=20 {
				self.wait(Duration::from_millis(20));
				let position = at(from + (to - from) * step as f32 / 20.0);
				self.window.dispatch_event(WindowEvent::PointerMoved { position });
			}
			self.wait(Duration::from_millis(300));
			self.window.dispatch_event(WindowEvent::PointerReleased {
				position: at(to),
				button,
			});
			self.window.dispatch_event(WindowEvent::PointerExited);
			self.wait(Duration::from_secs(3));
		}

		fn swipe(&self, x: f32, from: f32, to: f32) {
			let button = PointerEventButton::Left;
			let at = |y| slint::LogicalPosition::new(x, y);
			self.window.dispatch_event(WindowEvent::PointerPressed {
				position: at(from),
				button,
			});
			for step in 1..=5 {
				self.wait(Duration::from_millis(12));
				let position = at(from + (to - from) * step as f32 / 5.0);
				self.window.dispatch_event(WindowEvent::PointerMoved { position });
			}
			self.window.dispatch_event(WindowEvent::PointerReleased {
				position: at(to),
				button,
			});
		}

		fn glide(&self, frames: usize) {
			for _ in 0..frames {
				self.wait(Duration::from_millis(16));
			}
		}

		fn tap(&self, x: f32, y: f32) {
			self.drag(x, y, y);
		}
	}

	#[test]
	fn playsUpcomingSongsOnlyFromTheButton() {
		let screen = Screen::new();
		let app = &screen.app;
		app.set_upcoming(ModelRc::new(VecModel::from_iter((0..30).map(|index| UpcomingItem {
			id: index.to_string().into(),
			title: "Song".into(),
			artist: "Someone".into(),
			..Default::default()
		}))));
		let picked = Rc::new(std::cell::RefCell::new(String::new()));
		let seen = picked.clone();
		app.on_play_song(move |id| *seen.borrow_mut() = id.into());
		app.set_page(Page::Playing);
		screen.tap(570.0, 56.0);
		assert!(app.get_page() == Page::Upcoming);

		screen.tap(200.0, 120.0);
		assert_eq!(*picked.borrow(), "", "a tap on the row should do nothing");
		screen.drag(570.0, 268.0, 120.0);
		assert_eq!(*picked.borrow(), "", "scrolling over a button should not press it");
		screen.drag(570.0, 120.0, 300.0);
		screen.tap(570.0, 120.0);
		assert_eq!(*picked.borrow(), "0");
		assert!(app.get_page() == Page::Playing);
	}

	#[test]
	fn stopsAGlidingListWithoutPlaying() {
		let screen = Screen::new();
		let app = &screen.app;
		let build = |index: usize| Selection::Artist(format!("Artist {index}"));
		app.set_artists(ModelRc::new(VecModel::from_iter(
			(0..200).map(|index| buildMusicItem(&build(index))),
		)));
		app.set_all_music_count(200);
		app.set_tab(MusicTab::Artists);
		let played = Rc::new(Cell::new(0));
		let count = played.clone();
		app.on_play_music(move |_| count.set(count.get() + 1));
		screen.glide(5);
		screen.swipe(400.0, 300.0, 150.0);
		screen.glide(10);
		screen.swipe(400.0, 200.0, 200.0);
		screen.glide(60);
		assert_eq!(played.get(), 0, "a touch that stops the list should not play");
		screen.swipe(400.0, 200.0, 200.0);
		screen.glide(20);
		assert_eq!(played.get(), 1, "a touch on a resting list should play");

		app.set_upcoming(ModelRc::new(VecModel::from_iter((0..50).map(|index| UpcomingItem {
			id: index.to_string().into(),
			title: "Song".into(),
			..Default::default()
		}))));
		let count = played.clone();
		app.on_play_song(move |_| count.set(count.get() + 1));
		app.set_page(Page::Upcoming);
		screen.glide(5);
		screen.swipe(570.0, 300.0, 150.0);
		screen.glide(10);
		screen.swipe(570.0, 200.0, 200.0);
		screen.glide(60);
		assert_eq!(played.get(), 1, "a touch that stops the list should not press a button");
		let press = |y: f32| {
			screen.swipe(570.0, y, y);
			screen.glide(20);
		};
		press(200.0);
		press(230.0);
		assert!(played.get() > 1, "a button on a resting list should play");
	}

	fn buildSongs(files: &[&str]) -> Vec<Subject> {
		let build = |file: &&str| Subject::Song { file: file.to_string() };
		files.iter().map(build).collect()
	}

	#[test]
	fn loadsCoversWhileUpcomingIsOpen() {
		let screen = Screen::new();
		let app = &screen.app;
		let subjects = connectCovers(app);
		let readNewest = || {
			screen.wait(Duration::from_millis(20));
			subjects.try_iter().last()
		};
		let show = |files: &[&str]| {
			let build = |file: &&str| worker::UpcomingSong {
				id: format!("id {file}"),
				file: file.to_string(),
				title: "Song".into(),
				artist: String::new(),
				seconds: 1,
			};
			showUpdate(app, Update::Upcoming(files.iter().map(build).collect()), None);
		};
		let findShown = || -> Vec<bool> { app.get_upcoming().iter().map(|song| song.has_cover).collect() };

		show(&["one", "two", "one"]);
		assert_eq!(readNewest(), Some(vec![]), "the list is closed");
		app.set_page(Page::Upcoming);
		assert_eq!(readNewest(), Some(buildSongs(&["one", "two", "one"])));
		let cover = cover::Pixels::new(96, 96);
		for subject in buildSongs(&["one", "gone"]) {
			showCover(app, &subject, cover.clone());
		}
		assert_eq!(findShown(), [true, false, true]);
		assert_eq!(readNewest(), None, "a new cover does not start the list again");

		show(&["two", "three", "one"]);
		assert_eq!(findShown(), [false, false, true]);
		assert_eq!(readNewest(), Some(buildSongs(&["two", "three"])));
		app.set_page(Page::Playing);
		assert_eq!(readNewest(), Some(vec![]));
	}

	#[test]
	fn loadsCoversOfTheAlbumsOnTheScreen() {
		let screen = Screen::new();
		let app = &screen.app;
		let subjects = connectCovers(app);
		let readNewest = || {
			for _ in 0..3 {
				// The list is only built when the window draws or gets an event
				screen.window.dispatch_event(WindowEvent::PointerExited);
				screen.wait(Duration::from_millis(20));
			}
			subjects.try_iter().last()
		};
		let build = |index: usize| Selection::Album {
			title: format!("Album {}", index / 2),
			artist: format!("Artist {}", index % 2),
		};
		let find = |rows: std::ops::Range<usize>| -> Option<Vec<Subject>> {
			Some(rows.map(|row| buildSubject(&buildMusicItem(&build(row)))).collect())
		};
		let show = || showUpdate(app, Update::Albums((0..865).map(build).collect()), None);
		app.set_all_music_count(3000);
		show();
		assert_eq!(readNewest(), Some(vec![]), "another tab is open");
		app.set_tab(MusicTab::Albums);
		let count = {
			let newest = readNewest();
			let count = app.global::<ShownTiles>().get_count() as usize;
			assert!((8..=18).contains(&count), "shows {count}");
			assert_eq!(newest, find(0..count + COVERS_AHEAD));
			count
		};

		let cover = cover::Pixels::new(96, 96);
		showCover(app, &find(3..4).unwrap()[0], cover);
		let albums = app.get_albums();
		assert!(albums
			.iter()
			.enumerate()
			.all(|(row, album)| album.has_cover == (row == 3)));
		assert_eq!(readNewest(), None, "a new cover does not start the list again");

		app.set_tab(MusicTab::Genres);
		readNewest();
		app.set_tab(MusicTab::Albums);
		let newest = readNewest().unwrap();
		assert_eq!(
			newest.len(),
			count + COVERS_AHEAD - 1,
			"a cover on the screen does not load again"
		);

		screen.drag(200.0, 320.0, 40.0);
		let newest = readNewest().unwrap();
		let first = app.global::<ShownTiles>().get_first() as usize;
		assert!(first > 3);
		let mut nearby = find(first..first + count + COVERS_AHEAD).unwrap();
		nearby.extend(find(0..3).unwrap());
		nearby.extend(find(4..first).unwrap());
		assert_eq!(newest, nearby, "the covers on the screen come first");

		show();
		assert_eq!(
			readNewest().map(|newest| newest.len()),
			Some(first + count + COVERS_AHEAD),
			"a scan can bring new covers"
		);
		app.set_page(Page::Settings);
		assert_eq!(readNewest(), Some(vec![]));
		app.set_page(Page::Music);
		assert_eq!(readNewest(), find(0..count + COVERS_AHEAD));
		app.set_tab(MusicTab::Genres);
		assert_eq!(readNewest(), Some(vec![]));

		app.set_uses_home(true);
		app.set_tab(MusicTab::Albums);
		assert_eq!(readNewest(), Some(vec![]), "the home screen hides the list");
		app.set_is_at_home(false);
		assert!(readNewest().is_some_and(|newest| !newest.is_empty()));
	}

	#[test]
	fn loadsPlaylistIcons() {
		let screen = Screen::new();
		let app = &screen.app;
		let subjects = connectCovers(app);
		let show = |names: &[&str]| {
			let build = |name: &&str| worker::PlaylistGroup {
				name: name.to_string(),
				song_count: 0,
				songs: Vec::new(),
			};
			showUpdate(app, Update::Playlists(names.iter().map(build).collect()), None);
			screen.window.dispatch_event(WindowEvent::PointerExited);
			screen.wait(Duration::from_millis(20));
			subjects.try_iter().last()
		};
		let party = || Subject::Playlist {
			playlist: "Party".into(),
		};
		app.set_all_music_count(5);
		app.set_tab(MusicTab::Playlists);
		show(&["Best", "Party"]);
		showCover(app, &party(), cover::Pixels::new(96, 96));
		let shown: Vec<_> = app.get_playlists().iter().map(|item| item.has_cover).collect();
		assert_eq!(shown, [false, true]);
		assert_eq!(show(&["Party"]), Some(vec![party()]), "its songs may have changed");
	}

	#[test]
	fn dropsOldCoverRequests() {
		let mut data = std::io::Cursor::new(Vec::new());
		image::RgbImage::new(96, 96)
			.write_to(&mut data, image::ImageFormat::Png)
			.unwrap();
		let (sender, subjects) = channel();
		let sender = std::cell::RefCell::new(Some(sender));
		let send = |files| sender.borrow().as_ref().unwrap().send(buildSongs(files)).unwrap();
		send(&["one", "none", "two", "three"]);
		let find = |subject: &Subject| {
			let Subject::Song { file } = subject else { return None };
			match file.as_str() {
				"two" => send(&["four"]),
				"four" => drop(sender.take()),
				_ => (),
			}
			(file != "none").then(|| data.get_ref().clone())
		};
		let shown = std::cell::RefCell::new(Vec::new());
		loadCovers(&subjects, find, |subject, _| shown.borrow_mut().push(subject));
		assert_eq!(*shown.borrow(), buildSongs(&["one", "two", "four"]));
	}

	#[test]
	fn togglesTheFavouriteFromTheHeart() {
		let screen = Screen::new();
		let app = &screen.app;
		let taps = Rc::new(Cell::new(0));
		let seen = taps.clone();
		app.on_toggle_favourite(move || seen.set(seen.get() + 1));
		app.set_song_title("A Much Longer Title That Needs More Than One Line".into());
		app.set_page(Page::Playing);
		screen.tap(584.0, 210.0);
		assert_eq!(taps.get(), 1);
		app.set_is_airplay(true);
		screen.tap(584.0, 210.0);
		assert_eq!(taps.get(), 1, "a song from AirPlay has no heart");
	}

	#[test]
	fn picksFromLongListsInEachTab() {
		let screen = Screen::new();
		let app = &screen.app;
		let build = |kind| {
			let items = (0..2000).map(move |index| MusicItem {
				kind,
				song_count: 1,
				name: index.to_string().into(),
				title: index.to_string().into(),
				..Default::default()
			});
			ModelRc::new(VecModel::from_iter(items))
		};
		app.set_all_music_count(2000);
		app.set_genres(build(MusicKind::Genre));
		app.set_artists(build(MusicKind::Artist));
		app.set_albums(build(MusicKind::Album));
		app.set_playlists(build(MusicKind::Playlist));
		let picked = Rc::new(std::cell::RefCell::new(None));
		let seen = picked.clone();
		app.on_play_music(move |item| *seen.borrow_mut() = Some((item.kind, item.name.parse::<u32>().unwrap())));

		for (y, kind) in [
			(60.0, MusicKind::Genre),
			(126.0, MusicKind::Artist),
			(192.0, MusicKind::Album),
			(258.0, MusicKind::Playlist),
		] {
			screen.tap(70.0, y);
			for _ in 0..5 {
				screen.drag(200.0, 320.0, 120.0);
			}
			assert!(picked.borrow().is_none(), "scrolling should not pick anything");
			screen.tap(200.0, 200.0);
			let (picked_kind, index) = picked.take().expect("the tap should pick the row under it");
			assert!(picked_kind == kind);
			assert!((20..200).contains(&index), "picked {index}");
			assert!(app.get_page() == Page::Playing);
			app.set_page(Page::Music);
		}
	}

	#[test]
	fn dimsTheCoverUntilTheNextOneArrives() {
		let screen = Screen::new();
		let app = &screen.app;
		let play = |file: &str, elapsed| {
			let playing = worker::Playing {
				file: file.into(),
				elapsed,
				..Default::default()
			};
			showUpdate(app, Update::Playing(playing), None);
		};
		play("USB/one.mp3", 0);
		showUpdate(app, Update::Cover(Vec::new()), None);
		play("USB/one.mp3", 1);
		assert!(!app.get_is_cover_old(), "the song is still the same");
		play("USB/two.mp3", 0);
		assert!(app.get_is_cover_old());
		play("USB/two.mp3", 1);
		assert!(app.get_is_cover_old(), "its cover has not arrived yet");
		showUpdate(app, Update::Cover(Vec::new()), None);
		assert!(!app.get_is_cover_old());
	}

	#[test]
	fn playsFromTheShortcuts() {
		let screen = Screen::new();
		let app = &screen.app;
		let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
		let seen = picked.clone();
		app.on_play_music(move |item| seen.borrow_mut().push(item.kind));
		let build = |selection, song_count| Group { selection, song_count };
		let show = |groups| {
			showUpdate(app, Update::Genres(groups), None);
			app.set_page(Page::Music);
		};
		let (all_music, favourites) = ((250.0, 64.0), (500.0, 64.0));

		show(vec![
			build(Selection::All, 5),
			build(Selection::Genre("Jazz".into()), 5),
		]);
		assert_eq!(
			app.get_genres().row_count(),
			1,
			"the shortcuts should not be in the list"
		);
		screen.tap(favourites.0, favourites.1);
		assert!(picked.borrow().is_empty(), "there are no favourites to play");
		screen.tap(all_music.0, all_music.1);
		show(vec![build(Selection::All, 5), build(Selection::Favourites, 2)]);
		screen.tap(favourites.0, favourites.1);
		assert!(*picked.borrow() == [MusicKind::All, MusicKind::Favourites]);
	}

	#[test]
	fn doesNotPlayEmptyPlaylists() {
		let screen = Screen::new();
		let app = &screen.app;
		let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
		let seen = picked.clone();
		app.on_play_music(move |item| seen.borrow_mut().push(item.name.to_string()));
		app.set_all_music_count(5);
		app.set_tab(MusicTab::Playlists);
		let playlists =
			[("Empty", 0), ("Favourites", 3), ("Party", 2)].map(|(name, song_count)| worker::PlaylistGroup {
				name: name.into(),
				song_count,
				songs: Vec::new(),
			});
		showUpdate(app, Update::Playlists(playlists.into()), None);
		screen.tap(250.0, 130.0);
		assert!(app.get_page() == Page::Music);
		screen.tap(500.0, 130.0);
		assert_eq!(*picked.borrow(), ["Party"]);
	}

	#[test]
	fn opensListsFromTheHomeScreen() {
		let screen = Screen::new();
		let app = &screen.app;
		let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
		let seen = picked.clone();
		app.on_play_music(move |item| seen.borrow_mut().push(item.kind));
		let changes = Rc::new(std::cell::RefCell::new(Vec::new()));
		let seen_changes = changes.clone();
		app.on_home_changed(move |is_on| seen_changes.borrow_mut().push(is_on));
		app.set_all_music_count(5);

		app.set_page(Page::Settings);
		screen.tap(300.0, 345.0);
		assert_eq!(*changes.borrow(), [true]);
		app.set_page(Page::Music);
		for (x, y, tab) in [
			(88.0, 270.0, MusicTab::Playlists),
			(242.0, 270.0, MusicTab::Genres),
			(397.0, 270.0, MusicTab::Artists),
			(552.0, 270.0, MusicTab::Albums),
		] {
			screen.tap(x, y);
			assert!(app.get_tab() == tab && !app.get_is_at_home());
			screen.tap(60.0, 56.0);
			assert!(app.get_is_at_home());
		}
		screen.tap(320.0, 100.0);
		assert!(picked.borrow().is_empty(), "there are no favourites to play");
		app.set_favourites_count(2);
		screen.tap(320.0, 100.0);
		app.set_page(Page::Music);
		screen.tap(114.0, 100.0);
		assert!(*picked.borrow() == [MusicKind::Favourites, MusicKind::All]);
		app.set_page(Page::Music);
		screen.tap(526.0, 100.0);
		assert!(app.get_page() == Page::Settings);
	}

	#[test]
	fn remembersTheScreenSwitches() {
		let screen = Screen::new();
		let app = &screen.app;
		let folder = std::env::temp_dir().join(format!("hi-pi-switches-{}", std::process::id()));
		std::fs::create_dir_all(&folder).unwrap();
		let config = config::Config {
			rotation: 0,
			sleep_minutes: 0,
			brightness: 100,
			dim_brightness: 15,
			data_dir: folder.clone(),
			airplay_name: String::new(),
			web_port: None,
			dacs: Vec::new(),
			sources: Vec::new(),
		};
		connectScreen(app, &config);
		assert!(!app.get_uses_home() && app.get_shows_status_bar());
		ScreenSwitch::HomeScreen.save(&folder, true).unwrap();
		ScreenSwitch::StatusBar.save(&folder, false).unwrap();
		connectScreen(app, &config);
		assert!(app.get_uses_home() && !app.get_shows_status_bar());

		app.set_is_at_home(false);
		showUpdate(app, Update::ScreenSwitch(ScreenSwitch::HomeScreen, true), None);
		assert!(!app.get_is_at_home(), "nothing has changed");
		showUpdate(app, Update::ScreenSwitch(ScreenSwitch::HomeScreen, false), None);
		showUpdate(app, Update::ScreenSwitch(ScreenSwitch::StatusBar, true), None);
		assert!(!app.get_uses_home() && app.get_is_at_home() && app.get_shows_status_bar());

		let (requests, received) = channel();
		connectCallbacks(app, requests);
		app.invoke_home_changed(true);
		app.invoke_status_bar_changed(false);
		for expected in [(ScreenSwitch::HomeScreen, true), (ScreenSwitch::StatusBar, false)] {
			assert!(matches!(
				received.recv().unwrap(),
				Request::SetScreenSwitch(switch, is_on) if (switch, is_on) == expected
			));
		}
		std::fs::remove_dir_all(&folder).unwrap();
	}

	#[test]
	fn turnsTheScreenAround() {
		let folder = std::env::temp_dir().join(format!("hi-pi-flip-{}", std::process::id()));
		std::fs::create_dir_all(&folder).unwrap();
		assert_eq!(chooseRotation(90, isFlipped(&folder)), 90);
		saveSetting(&folder, FLIP_SETTING, "on").unwrap();
		assert_eq!(chooseRotation(90, isFlipped(&folder)), 270);
		assert_eq!(chooseRotation(270, true), 90);
		saveSetting(&folder, FLIP_SETTING, "off").unwrap();
		assert_eq!(chooseRotation(90, isFlipped(&folder)), 90);
		std::fs::remove_dir_all(&folder).unwrap();
	}

	#[test]
	fn flipsOnlyAfterASecondTap() {
		let screen = Screen::new();
		let app = &screen.app;
		let flips = Rc::new(Cell::new(0));
		let seen = flips.clone();
		app.on_flip_screen(move || seen.set(seen.get() + 1));
		app.set_page(Page::Settings);
		screen.drag(300.0, 300.0, 20.0);
		screen.wait(Duration::from_secs(2));
		let tap = || screen.tap(300.0, 315.0);
		tap();
		assert_eq!(flips.get(), 0, "one tap should only ask");
		screen.wait(Duration::from_secs(5));
		tap();
		assert_eq!(flips.get(), 0, "a late second tap should ask again");
		tap();
		assert_eq!(flips.get(), 1);
	}

	#[test]
	fn scansFromTheSettings() {
		let screen = Screen::new();
		let app = &screen.app;
		let scans = Rc::new(Cell::new(0));
		let seen = scans.clone();
		app.on_rescan(move || seen.set(seen.get() + 1));
		app.set_page(Page::Settings);
		app.set_is_scanning(true);
		screen.tap(300.0, 180.0);
		assert_eq!(scans.get(), 0, "a scan is already running");
		app.set_is_scanning(false);
		screen.tap(300.0, 180.0);
		assert_eq!(scans.get(), 1);
	}

	#[test]
	fn dimsWithoutTouchAndWakesWithoutPressing() {
		let screen = Screen::new();
		let app = &screen.app;
		app.set_sleep_after(600_000);
		app.set_is_playing(true);
		let dims = Rc::new(std::cell::RefCell::new(Vec::new()));
		let seen = dims.clone();
		app.on_set_dim(move |is_dim| seen.borrow_mut().push(is_dim));
		let wait = |seconds: u64| screen.wait(Duration::from_secs(seconds));

		wait(50);
		screen.tap(400.0, 250.0);
		wait(50);
		assert!(dims.borrow().is_empty(), "a touch should restart the wait");
		wait(20);
		assert_eq!(*dims.borrow(), [true]);
		wait(3600);
		assert!(!app.get_is_asleep(), "the screen should stay on while music plays");
		assert_eq!(*dims.borrow(), [true]);

		screen.tap(70.0, 324.0);
		assert_eq!(*dims.borrow(), [true, false]);
		assert!(
			app.get_page() == Page::Music,
			"the first touch should only wake the screen"
		);
		screen.tap(70.0, 324.0);
		assert!(app.get_page() == Page::Settings);
		wait(70);
		assert_eq!(*dims.borrow(), [true, false, true], "it should dim again");

		app.set_is_playing(false);
		wait(1);
		app.set_is_playing(true);
		wait(1);
		assert_eq!(
			dims.borrow().len(),
			3,
			"a pause from a phone should not light the screen"
		);
		app.set_is_playing(false);
		wait(300);
		let position = slint::LogicalPosition::new(400.0, 340.0);
		let button = PointerEventButton::Left;
		screen
			.window
			.dispatch_event(WindowEvent::PointerPressed { position, button });
		screen
			.window
			.dispatch_event(WindowEvent::PointerReleased { position, button });
		wait(400);
		assert!(
			!app.get_is_asleep(),
			"waking a dim screen should restart the wait for sleep"
		);
		wait(300);
		assert!(app.get_is_asleep());
		app.set_is_playing(true);
		wait(1);
		assert!(!app.get_is_asleep());
		assert_eq!(
			dims.borrow().last(),
			Some(&false),
			"music should light the screen again"
		);
	}

	#[test]
	fn lightsTheScreenForANotice() {
		let screen = Screen::new();
		let app = &screen.app;
		app.set_sleep_after(600_000);
		let lights = Rc::new(std::cell::RefCell::new(Vec::new()));
		let (dims, powers) = (lights.clone(), lights.clone());
		app.on_set_dim(move |is_dim| dims.borrow_mut().push(if is_dim { "dim" } else { "bright" }));
		app.on_set_screen_power(move |is_on| powers.borrow_mut().push(if is_on { "on" } else { "off" }));
		let wait = |seconds: u64| screen.wait(Duration::from_secs(seconds));
		let readLights = || std::mem::take(&mut *lights.borrow_mut());

		wait(50);
		app.set_notice("The music drive is disconnected".into());
		wait(50);
		assert!(readLights().is_empty(), "a notice should restart the wait");
		wait(20);
		assert_eq!(readLights(), ["dim"]);
		app.set_notice("".into());
		wait(1);
		assert!(
			readLights().is_empty(),
			"the end of a notice should not light the screen"
		);
		app.set_notice("No DAC is connected".into());
		wait(1);
		assert_eq!(readLights(), ["bright"]);

		wait(70);
		wait(600);
		wait(1);
		assert_eq!(
			readLights(),
			["dim", "off"],
			"a notice that stays should not keep the light on"
		);
		app.set_notice("The music drive is disconnected".into());
		wait(1);
		assert!(!app.get_is_asleep());
		assert_eq!(readLights(), ["on", "bright"]);
	}

	#[test]
	fn sleepsOnlyWhenIdleAndSilent() {
		let screen = Screen::new();
		let app = &screen.app;
		app.set_sleep_after(600_000);
		let powers = Rc::new(std::cell::RefCell::new(Vec::new()));
		let seen = powers.clone();
		app.on_set_screen_power(move |is_on| seen.borrow_mut().push(is_on));
		let wait = |minutes: u64| screen.wait(Duration::from_secs(minutes * 60));
		let tap = |x: f32, y: f32| screen.tap(x, y);

		wait(9);
		tap(400.0, 250.0);
		wait(9);
		assert!(!app.get_is_asleep(), "a touch should restart the wait");
		wait(2);
		assert!(app.get_is_asleep());
		assert!(powers.borrow().is_empty(), "the black frame must be shown first");
		screen.wait(Duration::from_secs(1));
		assert_eq!(*powers.borrow(), [false]);

		tap(70.0, 324.0);
		assert!(!app.get_is_asleep());
		assert_eq!(*powers.borrow(), [false, true]);
		assert!(
			app.get_page() == Page::Music,
			"the first touch should only wake the screen"
		);
		tap(70.0, 324.0);
		assert!(app.get_page() == Page::Settings);

		app.set_is_playing(true);
		wait(60);
		assert!(!app.get_is_asleep(), "the screen should stay on while music plays");
		app.set_is_playing(false);
		wait(9);
		assert!(!app.get_is_asleep(), "the wait should start when the music stops");
		wait(2);
		assert!(app.get_is_asleep());

		screen.wait(Duration::from_secs(1));
		screen.window.dispatch_event(WindowEvent::PointerMoved {
			position: slint::LogicalPosition::new(300.0, 200.0),
		});
		assert!(!app.get_is_asleep(), "moving a mouse should wake the screen");
		assert_eq!(*powers.borrow(), [false, true, false, true]);
		app.set_sleep_after(0);
		wait(60);
		assert!(!app.get_is_asleep(), "0 should turn sleep off");
	}
}
