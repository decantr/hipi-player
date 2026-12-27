mod backlight;
mod config;
mod cover;
mod dac;
#[cfg(target_os = "linux")]
mod display;
mod mpd;
mod settings;
mod sources;
mod worker;

use backlight::setBacklight;
use dac::Card;
use mpd::Output;
use settings::{readSetting, saveSetting};
use slint::{ComponentHandle, Image, ModelRc, VecModel};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::thread;
use worker::{Genre, Request, Selection, Update, Worker};

slint::include_modules!();

const MPD_PORT: u16 = 6600;
const BACKLIGHTS: &str = "/sys/class/backlight";

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let path = std::env::args().nth(1).unwrap_or("/etc/hi-pi/config.toml".into());
	let config = config::loadConfig(Path::new(&path))?;
	if config.rotation != 0 {
		std::env::set_var("SLINT_KMS_ROTATION", config.rotation.to_string());
	}

	let app = App::new()?;
	let (requests, received) = channel();
	connectCallbacks(&app, requests.clone());
	connectScreen(&app, &config);

	let weak_app = app.as_weak();
	let worker = Worker::new(config, asoundDir(), MPD_PORT, chooseOutput, move |update| {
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

fn asoundDir() -> PathBuf {
	std::env::var_os("HI_PI_ASOUND").map_or("/proc/asound".into(), PathBuf::from)
}

#[cfg(target_os = "macos")]
fn chooseOutput(_: &Card) -> Output {
	Output::Mac
}

#[cfg(not(target_os = "macos"))]
fn chooseOutput(card: &Card) -> Output {
	Output::Alsa(card.id.clone())
}

fn connectCallbacks(app: &App, requests: std::sync::mpsc::Sender<Request>) {
	let sender = |build: fn() -> Request| {
		let requests = requests.clone();
		move || {
			let _ = requests.send(build());
		}
	};
	app.on_toggle_play(sender(|| Request::TogglePlay));
	app.on_next(sender(|| Request::Next));
	app.on_previous(sender(|| Request::Previous));
	app.on_rescan(sender(|| Request::Rescan));
	let play_requests = requests.clone();
	app.on_play_genre(move |genre| {
		let selection = match genre.kind {
			GenreKind::All => Selection::All,
			GenreKind::Unsorted => Selection::Unsorted,
			GenreKind::Tagged => Selection::Genre(genre.title.into()),
		};
		let _ = play_requests.send(Request::Play(selection));
	});
	let song_requests = requests.clone();
	app.on_play_song(move |id| {
		let _ = song_requests.send(Request::PlaySong(id.into()));
	});
	app.on_pick_dac(move |id| {
		let _ = requests.send(Request::PickDac(id.into()));
	});
}

fn connectScreen(app: &App, config: &config::Config) {
	// The app may have stopped while the screen was asleep
	setBacklight(Path::new(BACKLIGHTS), true);
	app.set_sleep_after(i64::from(config.sleep_minutes) * 60_000);
	app.on_set_screen_power(|is_on| {
		#[cfg(target_os = "linux")]
		display::setDisplayPower(is_on);
		setBacklight(Path::new(BACKLIGHTS), is_on);
	});

	let data_dir = config.data_dir.clone();
	app.set_shows_status_bar(readSetting(&data_dir, "status-bar").as_deref() != Some("off"));
	app.on_status_bar_changed(move |is_shown| {
		if let Err(error) = saveSetting(&data_dir, "status-bar", if is_shown { "on" } else { "off" }) {
			eprintln!("!! could not save the status bar setting: {error}");
		}
	});
}

fn showUpdate(app: &App, update: Update, cover: Option<cover::Pixels>) {
	match update {
		Update::Genres(genres) => {
			app.set_genres(ModelRc::new(VecModel::from_iter(genres.iter().map(buildGenreItem))));
		}
		Update::Playing(playing) => {
			app.set_has_song(!playing.file.is_empty());
			app.set_song_title(playing.title.into());
			app.set_song_artist(playing.artist.into());
			app.set_song_genre(playing.genre.into());
			app.set_is_playing(playing.is_playing);
			app.set_elapsed(playing.elapsed as i32);
			app.set_duration(playing.duration as i32);
		}
		Update::Upcoming(songs) => {
			app.set_upcoming(ModelRc::new(VecModel::from_iter(songs.into_iter().map(|song| {
				UpcomingItem {
					id: song.id.into(),
					title: song.title.into(),
					artist: song.artist.into(),
				}
			}))));
		}
		Update::Cover(_) => {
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
		Update::Status(status) => {
			app.set_clock(status.clock.into());
			app.set_uptime(status.uptime.into());
			app.set_dac_name(status.dac.into());
			app.set_source_names(status.sources.into());
			app.set_has_network(status.has_network);
		}
	}
}

fn buildGenreItem(genre: &Genre) -> GenreItem {
	GenreItem {
		title: genre.selection.title().into(),
		song_count: genre.song_count as i32,
		kind: match genre.selection {
			Selection::All => GenreKind::All,
			Selection::Unsorted => GenreKind::Unsorted,
			Selection::Genre(_) => GenreKind::Tagged,
		},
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

		tap(570.0, 56.0);
		assert!(!app.get_is_asleep());
		assert_eq!(*powers.borrow(), [false, true]);
		assert!(
			app.get_page() == Page::Genres,
			"the first touch should only wake the screen"
		);
		tap(570.0, 56.0);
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
