use crate::dac::Card;
use crate::playlists::FAVOURITES;
use crate::search::{Index, Query};
use crate::settings::ScreenSwitch;
use crate::thumbnails::{Subject, Thumbnails};
use crate::worker::{
	Group, Playing, PlaylistChange, PlaylistGroup, QueueChange, Request, Selection, SongSource, UpcomingSong, Update,
};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Cursor, Read, Write};
use std::net::SocketAddr;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Response, Server};

const MATCH_LIMIT: usize = 20;
const BODY_LIMIT: u64 = 64 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(5);
const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const SCRIPT: &str = "text/javascript; charset=utf-8";
const JSON: &str = "application/json";
const SVG: &str = "image/svg+xml";
const KEEP: &str = "max-age=31536000, immutable";
const NOTE: &str = include_str!("../ui/icons/note.svg");
const COMPRESS_FROM: usize = 1000;

macro_rules! readIcons {
	($($name:literal),* $(,)?) => {
		[$(($name, include_str!(concat!("../ui/icons/", $name, ".svg")))),*]
	};
}

const ICONS: [(&str, &str); 22] = readIcons!(
	"back",
	"check",
	"cross",
	"forward",
	"handle",
	"heart",
	"heart-outline",
	"list",
	"nas",
	"next",
	"note",
	"pause",
	"pencil",
	"play",
	"plus",
	"previous",
	"settings",
	"shuffle",
	"spinner",
	"stop",
	"trash",
	"usb",
);

// With the icons inside, none of them appears later than the page
static STYLE: LazyLock<String> = LazyLock::new(|| {
	let mut style = include_str!("../web/style.css").to_string();
	style.push_str(":root {\n");
	for (name, icon) in ICONS {
		let icon = icon.trim().replace('%', "%25").replace('#', "%23").replace('"', "'");
		style.push_str(&format!("\t--icon-{name}: url(\"data:image/svg+xml,{icon}\");\n"));
	}
	style + "}\n"
});

static SCRIPT_TEXT: &str = include_str!("../web/app.js");

static PAGE: LazyLock<String> = LazyLock::new(|| {
	include_str!("../web/index.html")
		.replace("/style.css", &format!("/style.css?v={}", findVersion(&*STYLE)))
		.replace("/app.js", &format!("/app.js?v={}", findVersion(SCRIPT_TEXT)))
});

type Reply = Response<Cursor<Vec<u8>>>;

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum Command {
	Play { selection: Selection },
	PlayFile { file: String },
	PlayInOrder { selection: Selection, file: Option<String> },
	PlaySong { id: String },
	ToggleFavourite { file: String },
	TogglePlay,
	Next,
	Previous,
	StopAirplay,
	PickDac { id: String },
	SetScreenSwitch { switch: ScreenSwitch, is_on: bool },
	Rescan,
}

#[derive(Deserialize)]
struct Search {
	text: String,
}

#[derive(Deserialize)]
struct SongChange {
	name: String,
	#[serde(flatten)]
	change: PlaylistChange,
}

#[derive(Default)]
struct State {
	playing: Playing,
	genres: Vec<Group>,
	artists: Vec<Group>,
	albums: Vec<Selection>,
	playlists: Vec<PlaylistGroup>,
	upcoming: Vec<UpcomingSong>,
	dacs: Vec<Card>,
	current_dac: Option<String>,
	switching_to: Option<String>,
	shows_status_bar: bool,
	uses_home: bool,
	cover: Vec<u8>,
	notice: String,
	is_scanning: bool,
	is_cover_old: bool,
	version: u64,
	library_version: u64,
	upcoming_version: u64,
	cover_version: u64,
}

pub struct SharedState {
	state: Mutex<State>,
	changed: Condvar,
	library: Mutex<(u64, Arc<str>)>,
}

impl SharedState {
	pub fn new() -> Self {
		// A page that stays open over a restart must not mistake new data for what it already has
		let version = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.map_or(0, |time| time.as_millis() as u64);
		let state = State {
			version,
			library_version: version,
			upcoming_version: version,
			cover_version: version,
			..Default::default()
		};
		SharedState {
			state: Mutex::new(state),
			changed: Condvar::new(),
			library: Mutex::new((0, "".into())),
		}
	}

	fn lock(&self) -> MutexGuard<'_, State> {
		self.state.lock().unwrap_or_else(PoisonError::into_inner)
	}

	pub fn record(&self, update: &Update) {
		let mut state = self.lock();
		match update {
			Update::Genres(genres) => state.genres = genres.clone(),
			Update::Artists(artists) => state.artists = artists.clone(),
			Update::Albums(albums) => state.albums = albums.clone(),
			Update::Playlists(playlists) => state.playlists = playlists.clone(),
			Update::Playing(playing) => {
				state.is_cover_old |= playing.file != state.playing.file;
				state.playing = playing.clone();
			}
			Update::Notice(notice) => state.notice = notice.clone(),
			Update::Scanning(is_scanning) => state.is_scanning = *is_scanning,
			Update::Cover(cover) => {
				state.cover = cover.clone();
				state.cover_version += 1;
				state.is_cover_old = false;
			}
			Update::Upcoming(songs) => {
				state.upcoming = songs.clone();
				state.upcoming_version += 1;
			}
			Update::Dacs { cards, current } => {
				state.dacs = cards.clone();
				state.current_dac = current.clone();
			}
			Update::Switching(id) => state.switching_to = id.clone(),
			Update::ScreenSwitch(ScreenSwitch::StatusBar, is_on) => state.shows_status_bar = *is_on,
			Update::ScreenSwitch(ScreenSwitch::HomeScreen, is_on) => state.uses_home = *is_on,
			Update::Status(_) => return,
		}
		if matches!(
			update,
			Update::Genres(_) | Update::Artists(_) | Update::Albums(_) | Update::Playlists(_)
		) {
			state.library_version += 1;
		}
		state.version += 1;
		drop(state);
		self.changed.notify_all();
	}

	fn waitForChange(&self, seen_version: u64) {
		let state = self.lock();
		drop(
			self.changed
				.wait_timeout_while(state, CHANGE_TIMEOUT, |state| state.version == seen_version),
		);
	}

	fn describe(&self) -> Value {
		let state = self.lock();
		let playing = &state.playing;
		let describeDac = |card: &Card| json!({"id": card.id, "name": card.name, "is_current": state.current_dac.as_ref() == Some(&card.id)});
		json!({
			"dacs": state.dacs.iter().map(describeDac).collect::<Vec<_>>(),
			"switching_to": state.switching_to,
			"screen": {"status_bar": state.shows_status_bar, "home_screen": state.uses_home},
			"version": state.version,
			"library_version": state.library_version,
			"upcoming_version": state.upcoming_version,
			"cover_version": state.cover_version,
			"has_cover": !state.cover.is_empty(),
			"is_cover_old": state.is_cover_old,
			"is_scanning": state.is_scanning,
			"notice": state.notice,
			"file": playing.file,
			"title": playing.title,
			"artist": playing.artist,
			"album": playing.album,
			"source": match playing.source {
				SongSource::None => "",
				SongSource::Drive => "usb",
				SongSource::Network => "nas",
			},
			"collection": playing.selection.as_ref().map(Selection::title),
			"selection": playing.selection,
			"is_airplay": playing.is_airplay,
			"is_favourite": playing.is_favourite,
			"is_playing": playing.is_playing,
			"elapsed": playing.elapsed,
			"duration": playing.duration,
		})
	}

	fn describeUpcoming(&self) -> Value {
		let state = self.lock();
		json!({"version": state.upcoming_version, "songs": state.upcoming})
	}

	fn findGroups(&self, query: &Query) -> [Vec<Value>; 4] {
		let state = self.lock();
		let isShortcut = |group: &&Group| matches!(group.selection, Selection::All | Selection::Favourites);
		let readGroup = |group: &Group| (group.selection.clone(), Some(group.song_count));
		let playlists = state.playlists.iter();
		[
			findItems(
				playlists.map(|playlist| (selectPlaylist(playlist), Some(playlist.song_count))),
				query,
			),
			findItems(state.artists.iter().map(readGroup), query),
			findItems(state.albums.iter().map(|album| (album.clone(), None)), query),
			findItems(
				state.genres.iter().filter(|group| !isShortcut(group)).map(readGroup),
				query,
			),
		]
	}

	// Describing thousands of albums takes the Pi longer than all other work for a page
	fn readLibrary(&self) -> Arc<str> {
		let mut library = self.library.lock().unwrap_or_else(PoisonError::into_inner);
		let version = self.lock().library_version;
		if library.0 != version {
			*library = (version, formatJson(&self.describeLibrary()).into());
		}
		library.1.clone()
	}

	fn describeLibrary(&self) -> Value {
		let state = self.lock();
		let describeGroups = |groups: &[Group]| -> Vec<Value> {
			groups
				.iter()
				.map(|group| describeItem(&group.selection, Some(group.song_count)))
				.collect()
		};
		let albums = state.albums.iter().map(|album| describeItem(album, None));
		json!({
			"version": state.library_version,
			"genres": describeGroups(&state.genres),
			"artists": describeGroups(&state.artists),
			"playlists": state.playlists.iter().map(describePlaylist).collect::<Vec<_>>(),
			"albums": albums.collect::<Vec<_>>(),
		})
	}
}

fn findItems(items: impl Iterator<Item = (Selection, Option<u32>)>, query: &Query) -> Vec<Value> {
	let index = Index::new(items.map(|item| {
		let mut texts = vec![item.0.title().to_string()];
		if let Selection::Album { artist, .. } = &item.0 {
			texts.push(artist.clone());
		}
		(item, texts)
	}));
	let found = index.find(query).into_iter().take(MATCH_LIMIT);
	found
		.map(|(selection, count)| describeItem(&selection, count))
		.collect()
}

fn describeItem(selection: &Selection, song_count: Option<u32>) -> Value {
	let artist = match selection {
		Selection::Album { artist, .. } => artist.as_str(),
		_ => "",
	};
	json!({
		"title": selection.title(),
		"artist": artist,
		"song_count": song_count,
		"selection": selection,
	})
}

fn describePlaylist(playlist: &PlaylistGroup) -> Value {
	let mut item = describeItem(&selectPlaylist(playlist), Some(playlist.song_count));
	item["songs"] = json!(playlist.songs);
	let songs: Vec<_> = playlist
		.songs
		.iter()
		.map(|song| (&song.file, song.is_available))
		.collect();
	item["icon"] = json!({ "playlist": playlist.name, "version": findVersion(songs) });
	item
}

fn selectPlaylist(playlist: &PlaylistGroup) -> Selection {
	if playlist.name == FAVOURITES {
		Selection::Favourites
	} else {
		Selection::Playlist(playlist.name.clone())
	}
}

pub fn startServer(
	address: SocketAddr,
	state: Arc<SharedState>,
	thumbnails: Arc<Thumbnails>,
	requests: Sender<Request>,
) -> Result<u16, String> {
	let server = Server::http(address).map_err(|error| error.to_string())?;
	let port = server.server_addr().to_ip().map_or(0, |address| address.port());
	thread::spawn(move || {
		for mut request in server.incoming_requests() {
			let state = state.clone();
			let thumbnails = thumbnails.clone();
			let requests = requests.clone();
			// A phone that leaves the network in the middle of a cover must not hold up the others
			thread::spawn(move || {
				let reply = answer(&mut request, &state, &thumbnails, &requests);
				let accepts_gzip = request
					.headers()
					.iter()
					.any(|header| header.field.equiv("Accept-Encoding") && header.value.as_str().contains("gzip"));
				let _ = request.respond(if accepts_gzip { compress(reply) } else { reply });
			});
		}
	});
	Ok(port)
}

fn answer(
	request: &mut tiny_http::Request,
	state: &SharedState,
	thumbnails: &Thumbnails,
	requests: &Sender<Request>,
) -> Reply {
	let method = request.method().clone();
	let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
	let seen_version = query.strip_prefix("after=").and_then(|version| version.parse().ok());
	let path = path.to_string();
	match (method, path.as_str()) {
		(Method::Get, "/api/state") => {
			if let Some(version) = seen_version {
				state.waitForChange(version);
			}
			replyJson(&state.describe())
		}
		(Method::Get, "/api/library") => reply(state.readLibrary().as_bytes().to_vec(), JSON, "no-store"),
		(Method::Get, "/api/upcoming") => replyJson(&state.describeUpcoming()),
		(Method::Get, "/api/thumbnail") => match readSubject(query) {
			Some(subject) => replyCover(thumbnails.find(&subject).unwrap_or_default()),
			None => replyStatus(400),
		},
		(Method::Get, "/api/cover") => replyCover(state.lock().cover.clone()),
		(Method::Post, "/api/command") => match readBody(request) {
			Ok(command) => runCommand(command, state, requests),
			Err(status) => replyStatus(status),
		},
		(Method::Post, "/api/playlist") => match readBody(request) {
			Ok(SongChange { name, change }) => {
				sendChange(requests, |reply| Request::ChangePlaylist { name, change, reply })
			}
			Err(status) => replyStatus(status),
		},
		(Method::Post, "/api/queue") => match readBody::<QueueChange>(request) {
			Ok(change) => sendChange(requests, |reply| Request::ChangeQueue { change, reply }),
			Err(status) => replyStatus(status),
		},
		(Method::Post, "/api/search") => match readBody::<Search>(request) {
			Ok(search) => findMusic(&search.text, state, requests),
			Err(status) => replyStatus(status),
		},
		(Method::Get, "/") => reply(buildPage(state).into_bytes(), HTML, "no-store"),
		// Their addresses change with their content
		(Method::Get, "/style.css") => reply(STYLE.clone().into_bytes(), CSS, KEEP),
		(Method::Get, "/app.js") => reply(SCRIPT_TEXT.into(), SCRIPT, KEEP),
		(Method::Get, "/icons/note.svg") => reply(NOTE.into(), SVG, KEEP),
		(Method::Get, _) => replyStatus(404),
		_ => replyStatus(405),
	}
}

// The first thing on the screen is then the finished page, not an empty one that fills up
fn buildPage(state: &SharedState) -> String {
	let (now, upcoming) = (formatJson(&state.describe()), formatJson(&state.describeUpcoming()));
	let library = state.readLibrary();
	PAGE.replace(
		"{{start}}",
		&format!(r#"{{"state":{now},"library":{library},"upcoming":{upcoming}}}"#),
	)
}

// A song title must not be able to end the script element that holds it
fn formatJson(value: &Value) -> String {
	value.to_string().replace('<', "\\u003c")
}

fn findVersion(content: impl Hash) -> String {
	let mut hasher = DefaultHasher::new();
	content.hash(&mut hasher);
	format!("{:x}", hasher.finish())
}

fn compress(reply: Reply) -> Reply {
	let is_image = reply
		.headers()
		.iter()
		.any(|header| header.value.as_str().starts_with("image/"));
	if is_image || reply.data_length().is_none_or(|length| length < COMPRESS_FROM) {
		return reply;
	}
	let (status, headers) = (reply.status_code(), reply.headers().to_vec());
	let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
	let written = encoder.write_all(reply.into_reader().get_ref());
	let data = written.and_then(|_| encoder.finish()).expect("writing to memory works");
	headers
		.into_iter()
		.chain([Header::from_bytes("Content-Encoding", "gzip").expect("the header is plain text")])
		.fold(
			Response::from_data(data).with_status_code(status),
			Response::with_header,
		)
}

fn readBody<T: DeserializeOwned>(request: &mut tiny_http::Request) -> Result<T, u16> {
	// Browsers do not let other websites send this type, so they cannot control the music
	let is_json = request
		.headers()
		.iter()
		.any(|header| header.field.equiv("Content-Type") && header.value.as_str() == "application/json");
	if !is_json {
		return Err(415);
	}
	let mut body = Vec::new();
	request
		.as_reader()
		.take(BODY_LIMIT)
		.read_to_end(&mut body)
		.map_err(|_| 400u16)?;
	serde_json::from_slice(&body).map_err(|_| 400)
}

fn runCommand(command: Command, state: &SharedState, requests: &Sender<Request>) -> Reply {
	let request = match command {
		Command::Play { selection } => Request::Play(selection),
		Command::PlayFile { file } => Request::PlayFile(file),
		Command::PlayInOrder { selection, file } => Request::PlayInOrder { selection, file },
		Command::PlaySong { id } => Request::PlaySong(id),
		// The song may have changed since the page last looked
		Command::ToggleFavourite { file } if file != state.lock().playing.file => return replyStatus(409),
		Command::ToggleFavourite { .. } => Request::ToggleFavourite,
		Command::TogglePlay => Request::TogglePlay,
		Command::Next => Request::Next,
		Command::Previous => Request::Previous,
		Command::StopAirplay => Request::StopAirPlay,
		Command::PickDac { id } if state.lock().dacs.iter().all(|card| card.id != id) => return replyStatus(409),
		Command::PickDac { id } => Request::PickDac(id),
		Command::SetScreenSwitch { switch, is_on } => Request::SetScreenSwitch(switch, is_on),
		Command::Rescan if state.lock().is_scanning => return replyStatus(409),
		Command::Rescan => Request::Rescan,
	};
	replyStatus(if requests.send(request).is_ok() { 204 } else { 503 })
}

fn findMusic(text: &str, state: &SharedState, requests: &Sender<Request>) -> Reply {
	let mut answer = Value::Null;
	// Near matches would only hide the music that has the exact words
	for allows_typos in [false, true] {
		let (reply, songs) = channel();
		let _ = requests.send(Request::Search {
			text: text.to_string(),
			allows_typos,
			reply,
		});
		let Ok(found) = songs.recv_timeout(REPLY_TIMEOUT) else {
			return replyStatus(503);
		};
		let groups = state.findGroups(&Query::new(text, allows_typos));
		let is_empty = found.songs.is_empty() && groups.iter().all(Vec::is_empty);
		let [playlists, artists, albums, genres] = groups;
		answer = json!({
			"playlists": playlists,
			"artists": artists,
			"albums": albums,
			"genres": genres,
			"songs": found.songs,
			"has_more": found.has_more,
			"is_similar": allows_typos && !is_empty,
		});
		if !is_empty {
			break;
		}
	}
	replyJson(&answer)
}

fn sendChange(
	requests: &Sender<Request>,
	buildRequest: impl FnOnce(Sender<Result<String, String>>) -> Request,
) -> Reply {
	let (reply_to, result) = channel();
	let _ = requests.send(buildRequest(reply_to));
	match result.recv_timeout(REPLY_TIMEOUT) {
		Ok(Ok(name)) => replyJson(&json!({ "name": name })),
		Ok(Err(problem)) => reply(problem.into_bytes(), "text/plain; charset=utf-8", "no-store").with_status_code(409),
		Err(_) => replyStatus(503),
	}
}

fn readSubject(query: &str) -> Option<Subject> {
	let pairs = form_urlencoded::parse(query.as_bytes()).into_owned();
	let fields: serde_json::Map<_, _> = pairs.map(|(name, value)| (name, value.into())).collect();
	serde_json::from_value(fields.into()).ok()
}

fn replyCover(cover: Vec<u8>) -> Reply {
	match image::guess_format(&cover) {
		// The page asks for each cover with its version in the address
		Ok(format) => reply(cover, format.to_mime_type(), "max-age=86400"),
		Err(_) => replyStatus(404),
	}
}

fn replyJson(value: &Value) -> Reply {
	reply(formatJson(value).into_bytes(), JSON, "no-store")
}

fn replyStatus(status: u16) -> Reply {
	reply(Vec::new(), "text/plain", "no-store").with_status_code(status)
}

fn reply(data: Vec<u8>, kind: &str, cache: &str) -> Reply {
	let headers = [
		("Content-Type", kind),
		("Cache-Control", cache),
		("X-Content-Type-Options", "nosniff"),
		(
			"Content-Security-Policy",
			"default-src 'self'; img-src 'self' data:; frame-ancestors 'none'",
		),
	];
	headers
		.iter()
		.fold(Response::from_data(data), |response, (name, value)| {
			response.with_header(Header::from_bytes(*name, *value).expect("the headers are plain text"))
		})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::worker::{FoundSong, FoundSongs, ListedSong};
	use std::io::Write;
	use std::net::TcpStream;
	use std::sync::mpsc::Receiver;

	struct Page {
		port: u16,
		state: Arc<SharedState>,
		received: Receiver<Request>,
	}

	fn ask(port: u16, start: &str, body: &str) -> (u16, String) {
		let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
		let length = body.len();
		write!(
			stream,
			"{start}\r\nHost: hi-pi\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
		)
		.unwrap();
		let mut answer = Vec::new();
		stream.read_to_end(&mut answer).unwrap();
		let answer = String::from_utf8_lossy(&answer).into_owned();
		let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
		let (_, body) = answer.split_once("\r\n\r\n").unwrap();
		(status, body.to_string())
	}

	impl Page {
		fn new() -> Self {
			let state = Arc::new(SharedState::new());
			let (requests, received) = channel();
			let thumbnails = Arc::new(Thumbnails::new(0, std::path::Path::new("nowhere")));
			let port = startServer(([127, 0, 0, 1], 0).into(), state.clone(), thumbnails, requests).unwrap();
			Page { port, state, received }
		}

		fn ask(&self, start: &str, body: &str) -> (u16, String) {
			ask(self.port, start, body)
		}

		fn get(&self, path: &str) -> (u16, String) {
			self.ask(&format!("GET {path} HTTP/1.1"), "")
		}

		fn post(&self, path: &str, body: &str) -> (u16, String) {
			self.ask(&format!("POST {path} HTTP/1.1\r\nContent-Type: application/json"), body)
		}
	}

	#[test]
	fn compressesOnlyLongText() {
		let isCompressed = |reply: &Reply| {
			reply
				.headers()
				.iter()
				.any(|header| header.field.equiv("Content-Encoding"))
		};
		let text = "music ".repeat(1000);
		let long = compress(reply(text.clone().into(), CSS, KEEP).with_status_code(409));
		assert!(isCompressed(&long) && long.status_code() == 409);
		assert!(long.headers().iter().any(|header| header.value.as_str() == KEEP));
		let mut plain = String::new();
		flate2::read::GzDecoder::new(long.into_reader())
			.read_to_string(&mut plain)
			.unwrap();
		assert_eq!(plain, text);
		assert!(!isCompressed(&compress(reply("short".into(), CSS, KEEP))));
		assert!(!isCompressed(&compress(reply(text.into(), "image/jpeg", KEEP))));
	}

	#[test]
	fn asksForANewIconWhenAPlaylistChanges() {
		let findIcon = |files: &[&str]| {
			let song = |file: &&str| crate::worker::ListedSong {
				file: file.to_string(),
				title: String::new(),
				artist: String::new(),
				seconds: 0,
				is_available: true,
			};
			let playlist = PlaylistGroup {
				name: "Party".into(),
				song_count: 2,
				songs: files.iter().map(song).collect(),
			};
			describePlaylist(&playlist)["icon"].clone()
		};
		let icon = findIcon(&["one", "two"]);
		assert_eq!(icon["playlist"], "Party");
		assert_eq!(icon, findIcon(&["one", "two"]));
		assert_ne!(icon, findIcon(&["two", "one"]));
	}

	#[test]
	fn servesThePageAndItsState() {
		let page = Page::new();
		let (_, html) = page.get("/");
		for start in ["href=\"/icons/note.svg", "href=\"/style.css?v=", "src=\"/app.js?v="] {
			let (_, rest) = html.split_once(start).expect(start);
			let (kind, path) = start.split_once('"').unwrap();
			let address = format!("{path}{}", rest.split('"').next().unwrap());
			assert_eq!(page.get(&address).0, 200, "{kind} {address}");
		}
		assert_eq!(page.get("/../Cargo.toml").0, 404);
		assert_eq!(page.get("/api/cover").0, 404);
		assert_eq!(page.get("/api/thumbnail").0, 400);
		assert_eq!(page.get("/api/thumbnail?file=a").0, 404);
		let (file, album, artist) = ("A & B/50%é.mp3".into(), "4".into(), "AC/DC".into());
		assert_eq!(
			readSubject("file=A+%26+B%2F50%25%C3%A9.mp3"),
			Some(Subject::Song { file })
		);
		assert_eq!(
			readSubject("album=4&artist=AC%2FDC"),
			Some(Subject::Album { album, artist })
		);
		assert_eq!(
			readSubject("playlist=Party&version=1f"),
			Some(Subject::Playlist {
				playlist: "Party".into()
			})
		);

		let selection = Selection::Album {
			title: "4".into(),
			artist: "Foreigner".into(),
		};
		page.state.record(&Update::Albums(vec![selection.clone()]));
		page.state.record(&Update::Playing(Playing {
			title: "Say \"Hi\" <b>".into(),
			source: SongSource::Network,
			selection: Some(selection.clone()),
			..Default::default()
		}));
		let state: Value = serde_json::from_str(&page.get("/api/state").1).unwrap();
		assert_eq!(state["title"], "Say \"Hi\" <b>");
		assert_eq!(state["source"], "nas");
		assert_eq!(state["collection"], "4");
		let library: Value = serde_json::from_str(&page.get("/api/library").1).unwrap();
		assert_eq!(library["version"], state["library_version"]);
		let (_, html) = page.get("/");
		assert!(
			!html.contains("Say \\\"Hi\\\" <b>"),
			"a title must not become part of the page"
		);
		let start = html
			.split_once("id=\"start\">")
			.unwrap()
			.1
			.split_once("</script>")
			.unwrap()
			.0;
		let start: Value = serde_json::from_str(start).unwrap();
		assert_eq!((&start["state"], &start["library"]), (&state, &library));
		assert_eq!(start["upcoming"]["version"], state["upcoming_version"]);
		assert_eq!(library["albums"][0]["artist"], "Foreigner");

		let play = json!({"command": "play", "selection": library["albums"][0]["selection"]});
		assert_eq!(page.post("/api/command", &play.to_string()).0, 204);
		assert!(matches!(page.received.recv().unwrap(), Request::Play(picked) if picked == selection));
	}

	#[test]
	fn listsAndPlaysUpcomingSongs() {
		let page = Page::new();
		let read = |path| serde_json::from_str::<Value>(&page.get(path).1).unwrap();
		let old_version = read("/api/state")["upcoming_version"].clone();
		page.state.record(&Update::Upcoming(vec![UpcomingSong {
			id: "7".into(),
			file: "USB/urgent.mp3".into(),
			title: "Urgent".into(),
			artist: "Foreigner".into(),
			seconds: 270,
		}]));
		let upcoming = read("/api/upcoming");
		assert_ne!(upcoming["version"], old_version);
		assert_eq!(upcoming["version"], read("/api/state")["upcoming_version"]);
		assert_eq!(upcoming["songs"][0]["title"], "Urgent");
		let play = json!({"command": "play_song", "id": upcoming["songs"][0]["id"]});
		assert_eq!(page.post("/api/command", &play.to_string()).0, 204);
		assert!(matches!(page.received.recv().unwrap(), Request::PlaySong(id) if id == "7"));

		thread::scope(|scope| {
			let port = page.port;
			let start = "POST /api/queue HTTP/1.1\r\nContent-Type: application/json";
			let answer = scope.spawn(move || ask(port, start, r#"{"change":"move","id":"7","after":null}"#));
			let Request::ChangeQueue { change, reply } = page.received.recv().unwrap() else {
				unreachable!()
			};
			let (id, after) = ("7".into(), None);
			assert_eq!(change, QueueChange::Move { id, after });
			reply.send(Err("Gone".into())).unwrap();
			assert_eq!(answer.join().unwrap(), (409, "Gone".into()));
		});
	}

	#[test]
	fn changesTheSettings() {
		let page = Page::new();
		let read = || serde_json::from_str::<Value>(&page.get("/api/state").1).unwrap();
		let send = |command: Value| page.post("/api/command", &command.to_string()).0;
		let cards = ["Audio", "PS100"].map(|id| Card {
			id: id.into(),
			name: format!("{id} DAC"),
			is_usb: true,
			has_pops: false,
		});
		page.state.record(&Update::Dacs {
			cards: cards.into(),
			current: Some("PS100".into()),
		});
		page.state.record(&Update::Switching(Some("Audio".into())));
		page.state.record(&Update::ScreenSwitch(ScreenSwitch::HomeScreen, true));
		let state = read();
		assert_eq!(
			state["dacs"][1],
			json!({"id": "PS100", "name": "PS100 DAC", "is_current": true})
		);
		assert_eq!(state["dacs"][0]["is_current"], false);
		assert_eq!(state["switching_to"], "Audio");
		assert_eq!(state["screen"], json!({"status_bar": false, "home_screen": true}));

		assert_eq!(send(json!({"command": "pick_dac", "id": "Unplugged"})), 409);
		assert_eq!(send(json!({"command": "pick_dac", "id": "Audio"})), 204);
		assert!(matches!(page.received.recv().unwrap(), Request::PickDac(id) if id == "Audio"));
		let status_bar = json!({"command": "set_screen_switch", "switch": "status_bar", "is_on": true});
		assert_eq!(send(status_bar), 204);
		assert!(matches!(
			page.received.recv().unwrap(),
			Request::SetScreenSwitch(ScreenSwitch::StatusBar, true)
		));
		assert_eq!(send(json!({"command": "rescan"})), 204);
		assert!(matches!(page.received.recv().unwrap(), Request::Rescan));
		page.state.record(&Update::Scanning(true));
		assert_eq!(send(json!({"command": "rescan"})), 409);
	}

	#[test]
	fn answersAsSoonAsSomethingChanges() {
		let page = Page::new();
		let play = |state: &SharedState, file: &str| {
			state.record(&Update::Playing(Playing {
				file: file.into(),
				..Default::default()
			}));
		};
		let read = |path: &str| serde_json::from_str::<Value>(&page.get(path).1).unwrap();
		play(&page.state, "USB/one.mp3");
		page.state.record(&Update::Cover(Vec::new()));
		let old = read("/api/state");
		assert_eq!(old["is_cover_old"], false);

		let path = format!("/api/state?after={}", old["version"]);
		let started = std::time::Instant::now();
		let state = page.state.clone();
		let skipping = thread::spawn(move || {
			thread::sleep(Duration::from_millis(200));
			play(&state, "USB/two.mp3");
		});
		let new = read(&path);
		skipping.join().unwrap();
		assert!(
			started.elapsed() >= Duration::from_millis(200),
			"nothing had changed yet"
		);
		assert_eq!(new["file"], "USB/two.mp3");
		assert_eq!(new["is_cover_old"], true, "the cover is from the song before");
		assert_eq!(read(&path)["file"], "USB/two.mp3");
		assert!(started.elapsed() < CHANGE_TIMEOUT);
	}

	#[test]
	fn refusesOtherWebsitesAndOldPages() {
		let page = Page::new();
		let next = r#"{"command":"next"}"#;
		assert_eq!(page.ask("POST /api/command HTTP/1.1", next).0, 415);
		assert_eq!(page.ask("OPTIONS /api/command HTTP/1.1", "").0, 405);
		assert_eq!(page.post("/api/command", r#"{"command":"quit"}"#).0, 400);
		let favourite = r#"{"command":"toggle_favourite","file":"USB/old.mp3"}"#;
		assert_eq!(page.post("/api/command", favourite).0, 409);
		assert!(page.received.try_recv().is_err());
		assert_eq!(page.post("/api/command", next).0, 204);
		assert!(matches!(page.received.recv().unwrap(), Request::Next));
	}

	#[test]
	fn searchesSongsAndGroups() {
		let page = Page::new();
		let group = |selection, song_count| Group { selection, song_count };
		let beatles = Selection::Artist("The Beatles".into());
		page.state.record(&Update::Genres(vec![
			group(Selection::All, 9),
			group(Selection::Genre("All Sorts".into()), 1),
		]));
		page.state.record(&Update::Artists(vec![group(beatles.clone(), 3)]));
		page.state.record(&Update::Albums(vec![Selection::Album {
			title: "Help".into(),
			artist: "The Beatles".into(),
		}]));
		let song = FoundSong {
			file: "USB/one.mp3".into(),
			title: "Beetles".into(),
			artist: String::new(),
		};
		let search = |text: &str, songs: &[FoundSong]| -> (Value, usize) {
			thread::scope(|scope| {
				let body = json!({ "text": text }).to_string();
				let port = page.port;
				let start = "POST /api/search HTTP/1.1\r\nContent-Type: application/json";
				let answer = scope.spawn(move || ask(port, start, &body));
				let mut tries = 0;
				while let Ok(request) = page.received.recv_timeout(Duration::from_millis(500)) {
					let Request::Search { reply, .. } = request else {
						unreachable!()
					};
					tries += 1;
					let songs = songs.to_vec();
					reply.send(FoundSongs { songs, has_more: true }).unwrap();
				}
				(serde_json::from_str(&answer.join().unwrap().1).unwrap(), tries)
			})
		};

		let (found, tries) = search("beatles", &[]);
		assert_eq!(tries, 1);
		assert_eq!(found["artists"][0]["selection"], json!(beatles));
		assert_eq!(found["artists"][0]["song_count"], 3);
		assert_eq!(found["albums"][0]["title"], "Help");
		assert_eq!(found["is_similar"], false);
		assert_eq!(found["has_more"], true);

		let (found, tries) = search("beetles", &[]);
		assert_eq!(tries, 2);
		assert_eq!(found["artists"][0]["title"], "The Beatles");
		assert_eq!(found["is_similar"], true);

		let (found, tries) = search("beetles", &[song]);
		assert_eq!(tries, 1);
		assert_eq!(found["songs"][0]["title"], "Beetles");
		assert_eq!(found["artists"], json!([]));

		assert_eq!(search("nothing", &[]).0["is_similar"], false);
		let genres = search("all", &[]).0["genres"].clone();
		assert_eq!(genres.as_array().unwrap().len(), 1);
		assert_eq!(genres[0]["title"], "All Sorts");
	}

	#[test]
	fn listsAndChangesPlaylists() {
		let page = Page::new();
		let song = ListedSong {
			file: "USB/one.mp3".into(),
			title: "One".into(),
			artist: "Someone".into(),
			seconds: 90,
			is_available: false,
		};
		page.state.record(&Update::Playlists(vec![
			PlaylistGroup {
				name: FAVOURITES.into(),
				song_count: 0,
				songs: vec![song],
			},
			PlaylistGroup {
				name: "Party".into(),
				song_count: 0,
				songs: Vec::new(),
			},
		]));
		let library: Value = serde_json::from_str(&page.get("/api/library").1).unwrap();
		let playlists = &library["playlists"];
		assert_eq!(playlists[0]["selection"], json!({"kind": "favourites"}));
		assert_eq!(playlists[1]["selection"], json!({"kind": "playlist", "value": "Party"}));
		assert_eq!(playlists[0]["songs"][0]["seconds"], 90);
		assert_eq!(playlists[0]["songs"][0]["is_available"], false);

		let file = || "USB/one.mp3".to_string();
		for (body, wanted) in [
			(json!({"change": "create"}), PlaylistChange::Create { file: None }),
			(
				json!({"change": "create", "file": file()}),
				PlaylistChange::Create { file: Some(file()) },
			),
			(
				json!({"change": "move", "file": file(), "position": 2}),
				PlaylistChange::Move {
					file: file(),
					position: 2,
				},
			),
			(json!({"change": "delete"}), PlaylistChange::Delete),
		] {
			let mut body = body;
			body["name"] = json!("Party");
			let answer = thread::scope(|scope| {
				let port = page.port;
				let body = body.to_string();
				let start = "POST /api/playlist HTTP/1.1\r\nContent-Type: application/json";
				let answer = scope.spawn(move || ask(port, start, &body));
				let Request::ChangePlaylist { name, change, reply } = page.received.recv().unwrap() else {
					unreachable!()
				};
				assert_eq!((name.as_str(), change), ("Party", wanted));
				reply.send(Ok("New".into())).unwrap();
				answer.join().unwrap()
			});
			assert_eq!(answer, (200, json!({"name": "New"}).to_string()));
		}

		let play = json!({"command": "play_in_order", "selection": playlists[1]["selection"]});
		assert_eq!(page.post("/api/command", &play.to_string()).0, 204);
		assert!(matches!(
			page.received.recv().unwrap(),
			Request::PlayInOrder { file: None, .. }
		));
	}
}
