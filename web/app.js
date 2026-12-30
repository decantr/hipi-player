"use strict";

const RETRY_DELAY = 1000;
const SEARCH_DELAY = 250;
const MATCH_LIMIT = 20;
const SHORTCUTS = ["all", "favourites"];

const find = (id) => document.getElementById(id);
const tabs = [...document.querySelectorAll("[data-tab]")];

let state = {};
let library = { genres: [], artists: [], albums: [], playlists: [] };
let upcoming = { songs: [] };
let tab = "genres";
let songs = [];
let search_text = "";
let search_state = "";
let search_timer;
let is_watching = false;
let picked_song;

async function ask(path, body) {
	const options = body && {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(body),
	};
	const response = await fetch(path, { ...options, signal: AbortSignal.timeout(8000) });
	if (!response.ok) {
		throw new Error((await response.text()) || "The player did not answer. Try again");
	}
	return response.status === 204 ? null : response.json();
}

async function send(command, details) {
	try {
		await ask("/api/command", { command, ...details });
	} catch (error) {
		console.warn(error);
		update().catch(console.warn);
	}
}

async function update(seen_version) {
	const new_state = await ask(seen_version ? `/api/state?after=${seen_version}` : "/api/state");
	if (new_state.library_version !== library.version) {
		library = await ask("/api/library");
		state = new_state;
		showResults();
	}
	if (new_state.upcoming_version !== upcoming.version) {
		upcoming = await ask("/api/upcoming");
		find("upcoming-songs").replaceChildren(...upcoming.songs.map(buildUpcomingRow));
	}
	const has_new_selection = !isSame(state.selection, new_state.selection);
	state = new_state;
	if (has_new_selection) {
		showResults();
	}
	showPlaying();
	showNotice(state.notice || (state.is_scanning ? "Looking for new music…" : ""));
}

async function watch() {
	if (is_watching) {
		return;
	}
	is_watching = true;
	while (!document.hidden) {
		try {
			await update(state.version);
		} catch (error) {
			console.warn(error);
			showNotice("Can't reach hi-pi. Trying again…");
			await new Promise((resolve) => setTimeout(resolve, RETRY_DELAY));
		}
	}
	is_watching = false;
}

function isSame(first, second) {
	return JSON.stringify(first) === JSON.stringify(second);
}

function setIcon(element, name) {
	element.style.setProperty("--icon", `url("/icons/${name}.svg")`);
}

function setText(id, text) {
	if (find(id).textContent !== text) {
		find(id).textContent = text;
	}
}

function formatTime(seconds) {
	return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

function showNotice(text) {
	setText("notice", text);
	find("notice").hidden = !text;
}

function showPlaying() {
	const has_song = Boolean(state.file);
	const has_controls = has_song && !state.is_airplay;
	setText("collection", state.is_airplay ? "AirPlay" : state.collection || "");
	setText("title", has_song ? state.title : "Nothing is playing");
	setText("artist", state.artist);
	setText("album", state.album);
	setText("mini-title", state.title);
	setText("mini-artist", state.artist);
	setText("elapsed", formatTime(state.elapsed));
	setText("duration", formatTime(state.duration));
	find("bar").value = state.duration ? Math.min(1, state.elapsed / state.duration) : 0;
	find("mini").hidden = !has_song;
	find("mini-play").hidden = !has_controls;
	find("marks").hidden = !has_controls;
	find("controls").hidden = !has_controls;
	find("progress").hidden = !has_song;
	find("upcoming").hidden = !has_controls || !upcoming.songs.length;
	find("stop-airplay").hidden = !state.is_airplay;

	find("source").hidden = !state.source;
	if (state.source) {
		setIcon(find("source"), state.source);
		find("source").ariaLabel = state.source === "nas" ? "From the network" : "From the USB drive";
	}
	find("favourite").ariaPressed = String(state.is_favourite);
	setIcon(find("favourite").firstElementChild, state.is_favourite ? "heart" : "heart-outline");
	for (const icon of document.querySelectorAll(".play-icon")) {
		setIcon(icon, state.is_playing ? "pause" : "play");
		icon.parentElement.ariaLabel = state.is_playing ? "Pause" : "Play";
	}

	const image = find("cover-image");
	const address = state.has_cover ? `/api/cover?v=${state.cover_version}` : "";
	if (image.dataset.address !== address) {
		image.dataset.address = address;
		image.hidden = !address;
		if (address) {
			image.classList.add("old");
			image.src = address;
		}
	} else if (state.is_cover_old) {
		image.classList.add("old");
	}
}

function buildRow(item, act) {
	const row = document.createElement("button");
	row.type = "button";
	row.className = "row";
	const names = document.createElement("div");
	const title = document.createElement("strong");
	title.textContent = item.title;
	names.append(title);
	if (item.artist) {
		const artist = document.createElement("span");
		artist.textContent = item.artist;
		names.append(artist);
	}
	row.append(names);
	if (Number.isInteger(item.song_count)) {
		const count = document.createElement("small");
		count.textContent = item.song_count;
		row.append(count);
	}
	if (item.selection && isSame(item.selection, state.selection)) {
		row.classList.add("current");
	}
	row.addEventListener("click", act);
	return row;
}

function startMusic(command, details) {
	send(command, details);
	document.body.classList.add("shows-playing");
}

function buildMusicRow(item) {
	const row = buildRow(item, () => startMusic("play", { selection: item.selection }));
	row.disabled = item.song_count === 0;
	return row;
}

function buildSongRow(song) {
	const box = document.createElement("div");
	box.className = "song";
	const add = document.createElement("button");
	add.type = "button";
	add.className = "add";
	add.ariaLabel = `Add ${song.title} to playlist`;
	add.append(buildIcon("plus"));
	add.addEventListener("click", () => openPicker(song));
	box.append(buildRow(song, () => startMusic("play_file", { file: song.file })), add);
	return box;
}

function buildIcon(name) {
	const icon = document.createElement("i");
	icon.className = "icon";
	setIcon(icon, name);
	return icon;
}

function buildPickerRow(playlist) {
	const has_song = playlist.files.includes(picked_song.file);
	const count = playlist.files.length;
	const row = buildRow({ title: playlist.title, artist: `${count} ${count === 1 ? "song" : "songs"}` }, () => {
		row.disabled = true;
		changePlaylist(playlist.title, has_song ? "remove" : "add");
	});
	row.ariaPressed = String(has_song);
	row.prepend(buildIcon("list"));
	row.append(buildIcon(has_song ? "check" : "plus"));
	return row;
}

function showPickerRows() {
	find("picker-lists").replaceChildren(...library.playlists.map(buildPickerRow));
	find("picker-existing").hidden = !library.playlists.length;
}

function showProblem(text) {
	setText("picker-problem", text);
	find("picker-problem").hidden = !text;
}

function openPicker(song) {
	picked_song = song;
	setText("picker-song", song.artist ? `${song.title}, ${song.artist}` : song.title);
	showProblem("");
	find("picker-form").reset();
	showPickerRows();
	find("picker").showModal();
}

async function changePlaylist(name, change) {
	try {
		await ask("/api/playlist", { name, file: picked_song.file, change });
		showProblem("");
		if (change === "create") {
			find("picker-form").reset();
		}
	} catch (error) {
		showProblem(error.message);
	}
	await update().catch(console.warn);
	showPickerRows();
}

function buildUpcomingRow(song) {
	return buildRow(song, () => {
		send("play_song", { id: song.id });
		find("playing").scrollTop = 0;
	});
}

function buildMessage(text) {
	const message = document.createElement("p");
	message.textContent = text;
	return message;
}

function buildSearchMessage() {
	if (search_state !== "searching") {
		return search_state === "failed" ? [buildMessage("Could not search the songs")] : [];
	}
	const message = buildMessage("Searching songs…");
	message.className = "searching";
	message.prepend(buildIcon("spinner"));
	return [message];
}

function isShortcut(item) {
	return SHORTCUTS.includes(item.selection.kind);
}

function buildSection(name, rows) {
	const heading = document.createElement("h2");
	heading.textContent = name;
	return rows.length ? [heading, ...rows] : [];
}

function findMatches(items) {
	const words = search_text.toLowerCase().split(/\s+/);
	const isMatch = (item) => {
		const text = `${item.title} ${item.artist}`.toLowerCase();
		return words.every((word) => text.includes(word));
	};
	return items.filter(isMatch).slice(0, MATCH_LIMIT).map(buildMusicRow);
}

function showResults() {
	for (const button of tabs) {
		button.ariaCurrent = String(button.dataset.tab === tab);
	}
	find("tabs").hidden = Boolean(search_text);
	find("shortcuts").replaceChildren(...library.genres.filter(isShortcut).map(buildMusicRow));
	const lists = { ...library, genres: library.genres.filter((item) => !isShortcut(item)) };
	const rows = search_text
		? [
			...buildSection("Playlists", findMatches(lists.playlists)),
			...buildSection("Artists", findMatches(lists.artists)),
			...buildSection("Albums", findMatches(lists.albums)),
			...buildSection("Genres", findMatches(lists.genres)),
			...buildSection("Songs", songs.map(buildSongRow)),
			...buildSearchMessage(),
		]
		: lists[tab].map(buildMusicRow);
	const tab_text = tab === "playlists" ? "No playlists yet. Tap + on a song to make one" : "No music found";
	const empty_text = search_text ? "Nothing found" : tab_text;
	find("results").replaceChildren(...(rows.length ? rows : [buildMessage(empty_text)]));
}

async function searchSongs() {
	const text = search_text;
	let found = [];
	let new_state = "";
	try {
		found = await ask("/api/search", { text });
	} catch (error) {
		console.warn(error);
		new_state = "failed";
	}
	if (text === search_text) {
		songs = found;
		search_state = new_state;
		showResults();
	}
}

find("search").addEventListener("input", (event) => {
	search_text = event.target.value.trim();
	songs = [];
	search_state = search_text ? "searching" : "";
	clearTimeout(search_timer);
	if (search_text) {
		search_timer = setTimeout(searchSongs, SEARCH_DELAY);
	}
	showResults();
	find("library").scrollTop = 0;
});

for (const button of tabs) {
	button.addEventListener("click", () => {
		tab = button.dataset.tab;
		showResults();
		find("library").scrollTop = 0;
	});
}

for (const button of document.querySelectorAll("[data-command]")) {
	button.addEventListener("click", () => send(button.dataset.command));
}

for (const icon of document.querySelectorAll("[data-icon]")) {
	setIcon(icon, icon.dataset.icon);
}

find("add").addEventListener("click", () => openPicker(state));
find("picker-close").addEventListener("click", () => find("picker").close());
find("picker").addEventListener("click", (event) => {
	const box = find("picker").getBoundingClientRect();
	const is_outside = event.clientY < box.top || event.clientY > box.bottom || event.clientX < box.left || event.clientX > box.right;
	if (event.target === find("picker") && is_outside) {
		find("picker").close();
	}
});
find("picker-form").addEventListener("submit", (event) => {
	event.preventDefault();
	changePlaylist(find("picker-name").value.trim(), "create");
});
find("favourite").addEventListener("click", () => send("toggle_favourite", { file: state.file }));
find("open").addEventListener("click", () => document.body.classList.add("shows-playing"));
find("close").addEventListener("click", () => document.body.classList.remove("shows-playing"));
find("cover-image").addEventListener("load", (event) => event.target.classList.remove("old"));
find("cover-image").addEventListener("error", (event) => {
	event.target.hidden = true;
});
document.addEventListener("visibilitychange", () => {
	if (!document.hidden) {
		update().catch(console.warn);
		watch();
	}
});

showResults();
watch();
