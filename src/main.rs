mod config;
mod cover;
mod dac;
mod mpd;
mod settings;
mod sources;
mod worker;

use dac::Card;
use mpd::Output;
use slint::{ComponentHandle, Image, ModelRc, VecModel};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::thread;
use worker::{Genre, Request, Selection, Update, Worker};

slint::include_modules!();

const MPD_PORT: u16 = 6600;

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let path = std::env::args().nth(1).unwrap_or("/etc/hi-pi/config.toml".into());
	let config = config::loadConfig(Path::new(&path))?;
	if config.rotation != 0 {
		std::env::set_var("SLINT_KMS_ROTATION", config.rotation.to_string());
	}

	let app = App::new()?;
	let (requests, received) = channel();
	connectCallbacks(&app, requests.clone());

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
	app.on_pick_dac(move |id| {
		let _ = requests.send(Request::PickDac(id.into()));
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
		Update::Notice(notice) => app.set_notice(notice.into()),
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
