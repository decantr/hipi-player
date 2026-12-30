"use strict";

const RETRY_DELAY = 1000;
const SEARCH_DELAY = 250;
const MESSAGE_TIME = 6000;
const SCROLL_EDGE = 60;
const SCROLL_STEP = 8;
const COVER_LIMIT = 2;
const SHORTCUTS = ["all", "favourites"];
const SCREEN_SWITCHES = { status_bar: "Status bar", home_screen: "Home screen" };

const find = (id) => document.getElementById(id);
const tabs = [...document.querySelectorAll("[data-tab]")];

let { state, library, upcoming } = JSON.parse(find("start").textContent);
const saved_tab = localStorage.getItem("tab");
let tab = tabs.some((button) => button.dataset.tab === saved_tab) ? saved_tab : "genres";
let open_name = null;
let is_adding = false;
let shown_playlist;
let loading_covers = 0;
let dragged;
let undo;
let message_timer;
let old_name;
let is_watching = false;
let picked_song;
let shown_settings;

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
		// A song that had no cover can have one after a scan
		known_covers.forEach((has_cover, address) => has_cover || known_covers.delete(address));
		state = new_state;
		showResults();
		showPlaylist();
		searches.forEach(runSearch);
	}
	if (new_state.upcoming_version !== upcoming.version) {
		upcoming = await ask("/api/upcoming");
		showUpcoming();
	}
	const has_new_selection = !isSame(state.selection, new_state.selection);
	state = new_state;
	if (has_new_selection) {
		showResults();
	}
	showState();
}

function showState() {
	showPlaylist();
	showPlaying();
	showSettings();
	showNotice(state.notice || (state.is_scanning ? "Looking for new music…" : ""));
}

async function watch() {
	if (is_watching) {
		return;
	}
	is_watching = true;
	let failures = 0;
	while (!document.hidden) {
		try {
			await update(state.version);
			failures = 0;
		} catch (error) {
			console.warn(error);
			failures += 1;
			// Safari fails the last request of a page that reloads, while that page is still on the screen
			if (failures > 1) {
				showNotice("Can't reach hi-pi. Trying again…");
			}
			await new Promise((resolve) => setTimeout(resolve, RETRY_DELAY));
		}
	}
	is_watching = false;
}

function isSame(first, second) {
	return JSON.stringify(first) === JSON.stringify(second);
}

function setIcon(element, name) {
	element.style.setProperty("--icon", `var(--icon-${name})`);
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
	if (item.selection.kind === "album") {
		addCover(row, { album: item.selection.value.title, artist: item.selection.value.artist });
	}
	return row;
}

function buildPlaylistRow(playlist) {
	const row = buildRow(playlist, () => openPlaylist(playlist.title));
	row.append(buildIcon("forward"));
	addCover(row, playlist.icon);
	return row;
}

function buildNewRow() {
	const row = buildRow({ title: "New playlist" }, () => openNaming(null));
	row.classList.add("new");
	row.prepend(buildIcon("plus"));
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
	const row = buildRow(song, () => startMusic("play_file", { file: song.file }));
	addCover(row, { file: song.file });
	box.append(row, add);
	return box;
}

// Only two at a time, because a browser opens few connections and a tap needs one
const cover_queue = new Set();
const known_covers = new Map();
const cover_watcher = new IntersectionObserver((entries) => {
	for (const { target, isIntersecting } of entries) {
		if (isIntersecting) {
			cover_queue.add(target);
		} else {
			cover_queue.delete(target);
		}
	}
	loadCovers();
});

function addCover(row, song) {
	const cover = document.createElement("div");
	cover.className = "thumbnail";
	const image = document.createElement("img");
	image.alt = "";
	image.hidden = true;
	cover.append(buildIcon("note"), image);
	row.prepend(cover);
	if (!song) {
		return;
	}
	const address = `/api/thumbnail?${new URLSearchParams(song)}`;
	cover.dataset.address = address;
	if (known_covers.get(address)) {
		image.src = address;
		image.hidden = false;
	} else if (!known_covers.has(address)) {
		cover_watcher.observe(cover);
	}
}

function loadCovers() {
	for (const cover of cover_queue) {
		if (loading_covers === COVER_LIMIT) {
			return;
		}
		cover_queue.delete(cover);
		cover_watcher.unobserve(cover);
		if (cover.isConnected) {
			loadCover(cover);
		}
	}
}

function loadCover(cover) {
	const { address } = cover.dataset;
	const image = cover.querySelector("img");
	const finish = (has_cover) => {
		loading_covers -= 1;
		known_covers.set(address, has_cover);
		image.hidden = !has_cover;
		loadCovers();
	};
	loading_covers += 1;
	image.addEventListener("load", () => finish(true), { once: true });
	image.addEventListener("error", () => finish(false), { once: true });
	image.src = address;
}

function buildIcon(name) {
	const icon = document.createElement("i");
	icon.className = "icon";
	setIcon(icon, name);
	return icon;
}

function buildSpinner() {
	const spinner = buildIcon("spinner");
	spinner.classList.add("spinning");
	return spinner;
}

function buildOutputRow(dac) {
	const row = buildRow({ title: dac.name }, () => send("pick_dac", { id: dac.id }));
	row.disabled = Boolean(state.switching_to);
	row.ariaPressed = String(dac.is_current);
	if (state.switching_to === dac.id) {
		row.append(buildSpinner());
	} else if (dac.is_current) {
		row.append(buildIcon("check"));
	}
	return row;
}

function buildScanRow(song_count) {
	const title = state.is_scanning ? "Scanning for music" : "Scan for music";
	const row = buildRow({ title, artist: countSongs(song_count) }, () => send("rescan"));
	row.disabled = state.is_scanning;
	if (state.is_scanning) {
		row.append(buildSpinner());
	}
	return row;
}

function showSwitches() {
	const rows = [...find("switches").children];
	Object.keys(SCREEN_SWITCHES).forEach((name, index) => {
		rows[index].ariaChecked = String(state.screen[name]);
	});
}

function buildSwitchRow([name, title]) {
	const row = buildRow({ title }, () => send("set_screen_switch", { switch: name, is_on: !state.screen[name] }));
	const knob = document.createElement("i");
	knob.className = "switch";
	row.setAttribute("role", "switch");
	row.append(knob);
	return row;
}

function showSettings() {
	const all_music = library.genres.find((item) => item.selection.kind === "all");
	const song_count = all_music ? all_music.song_count : 0;
	const settings = [state.dacs, state.switching_to, state.is_scanning, song_count];
	showSwitches();
	// New rows each second would swallow a tap that is in progress
	if (isSame(settings, shown_settings)) {
		return;
	}
	shown_settings = settings;
	const outputs = state.dacs.map(buildOutputRow);
	find("outputs").replaceChildren(...(outputs.length ? outputs : [buildMessage("No DAC is connected")]));
	find("scan").replaceChildren(buildScanRow(song_count));
}

function buildPickerRow(playlist) {
	const has_song = hasSong(playlist, picked_song);
	const row = buildRow({ title: playlist.title, artist: countSongs(playlist.songs.length) }, () => {
		row.disabled = true;
		pickPlaylist(playlist.title, has_song ? "remove" : "add");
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

async function pickPlaylist(name, change) {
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

function showUpcoming() {
	// New rows would end a drag that is in progress
	if (dragged) {
		return;
	}
	const rows = upcoming.songs.map((song) => {
		const row = buildRow(song, () => {
			send("play_song", { id: song.id });
			find("playing").scrollTop = 0;
		});
		addCover(row, { file: song.file });
		return buildListedRow(upcoming_list, song.id, song, row);
	});
	find("upcoming-songs").replaceChildren(...rows);
}

function buildMessage(text) {
	const message = document.createElement("p");
	message.textContent = text;
	return message;
}

function buildSearchMessage(search) {
	if (search.state !== "searching") {
		return search.state === "failed" ? [buildMessage("Could not search the music")] : [];
	}
	const message = buildMessage("Searching…");
	message.className = "searching";
	message.prepend(buildSpinner());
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

function buildMatches({ found }) {
	const matches = [
		...buildSection("Playlists", (found.playlists || []).map(buildPlaylistRow)),
		...buildSection("Artists", (found.artists || []).map(buildMusicRow)),
		...buildSection("Albums", (found.albums || []).map(buildMusicRow)),
		...buildSection("Genres", (found.genres || []).map(buildMusicRow)),
		...buildSection("Songs", (found.songs || []).map(buildSongRow)),
	];
	return addSearchMessages(main_search, matches);
}

function addSearchMessages(search, rows) {
	const { text, found } = search;
	const before = found.is_similar && rows.length ? [buildMessage(`Nothing matches “${text}”. These are similar`)] : [];
	const after = found.has_more ? [buildMessage(`Only the best ${found.songs.length} songs are here. Type more to find others`)] : [];
	const messages = [...before, ...rows, ...after, ...buildSearchMessage(search)];
	return messages.length || !text ? messages : [buildMessage("Nothing found")];
}

function buildTab() {
	if (tab === "playlists") {
		return [buildNewRow(), ...library.playlists.map(buildPlaylistRow)];
	}
	const rows = library[tab].filter((item) => !isShortcut(item)).map(buildMusicRow);
	return rows.length ? rows : [buildMessage("No music found")];
}

function showResults() {
	for (const button of tabs) {
		button.ariaCurrent = String(button.dataset.tab === tab);
	}
	find("tabs").hidden = Boolean(main_search.text);
	find("shortcuts").replaceChildren(...library.genres.filter(isShortcut).map(buildMusicRow));
	find("results").replaceChildren(...(main_search.text ? buildMatches(main_search) : buildTab()));
}

function countSongs(count) {
	return `${count} ${count === 1 ? "song" : "songs"}`;
}

function describeLength(seconds) {
	const minutes = Math.round(seconds / 60);
	return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

function hasSong(playlist, song) {
	return playlist.songs.some((other) => other.file === song.file);
}

function findOpenPlaylist() {
	return library.playlists.find((playlist) => playlist.title === open_name);
}

function openPlaylist(name) {
	open_name = name;
	hideMessage();
	showPlaylist();
	find("library").scrollTop = 0;
}

function closePlaylist() {
	open_name = null;
	is_adding = false;
	hideMessage();
	showPlaylist();
	find("library").scrollTop = 0;
}

function showPlaylist() {
	const playlist = findOpenPlaylist();
	if (!playlist) {
		open_name = null;
		is_adding = false;
	}
	find("browse").hidden = Boolean(playlist);
	find("playlist").hidden = !playlist || is_adding;
	find("adding").hidden = !is_adding;
	const playing_file = state.is_airplay ? "" : state.file;
	const new_playlist = [playlist, playing_file, is_adding];
	// New rows would end a drag that is in progress
	if (!playlist || dragged || isSame(new_playlist, shown_playlist)) {
		return;
	}
	shown_playlist = structuredClone(new_playlist);
	if (is_adding) {
		showAdding();
		return;
	}
	const is_favourites = playlist.selection.kind === "favourites";
	const seconds = playlist.songs.reduce((sum, song) => sum + song.seconds, 0);
	setText("playlist-name", playlist.title);
	setText("playlist-details", playlist.songs.length ? `${countSongs(playlist.songs.length)}, ${describeLength(seconds)}` : "");
	find("rename").hidden = is_favourites;
	find("delete").hidden = is_favourites;
	find("shuffle").disabled = !playlist.song_count;
	find("play-in-order").disabled = !playlist.song_count;
	const rows = playlist.songs.map((song) => {
		const item = { title: song.title, artist: song.is_available ? song.artist : "Not connected" };
		const row = buildRow(item, () => startMusic("play_in_order", { selection: playlist.selection, file: song.file }));
		row.disabled = !song.is_available;
		row.classList.toggle("current", song.file === playing_file);
		addCover(row, song.is_available && { file: song.file });
		return buildListedRow(playlist_list, song.file, song, row);
	});
	find("playlist-songs").replaceChildren(...(rows.length ? rows : [buildMessage("No songs yet")]));
}

function buildListedRow(list, key, song, row) {
	const box = document.createElement("div");
	box.className = "listed";
	box.dataset.key = key;
	const time = document.createElement("small");
	time.textContent = formatTime(song.seconds);
	row.append(time);
	const handle = buildIconButton("handle", "handle", `Move ${song.title}. Use the up and down arrow keys`);
	handle.addEventListener("pointerdown", (event) => startDrag(event, box, list));
	handle.addEventListener("keydown", (event) => moveWithKeys(event, box, list));
	const remove = buildIconButton("remove", "cross", `Remove ${song.title}`);
	remove.addEventListener("click", () => list.remove(song));
	box.append(row, handle, remove);
	return box;
}

function buildIconButton(name, icon, label) {
	const button = document.createElement("button");
	button.type = "button";
	button.className = name;
	button.ariaLabel = label;
	button.append(buildIcon(icon));
	return button;
}

async function changePlaylist(name, change, details) {
	try {
		return await ask("/api/playlist", { name, change, ...details });
	} finally {
		await update().catch(console.warn);
	}
}

async function changeOpenPlaylist(change, details) {
	try {
		await changePlaylist(open_name, change, details);
		return true;
	} catch (error) {
		showMessage("library", error.message);
		return false;
	}
}

async function changeQueue(change, details) {
	try {
		await ask("/api/queue", { change, ...details });
		return true;
	} catch (error) {
		showMessage("playing", error.message);
		return false;
	} finally {
		await update().catch(console.warn);
	}
}

function showMessage(pane, text, new_undo) {
	undo = new_undo;
	find(pane).append(find("message"));
	setText("message-text", text);
	find("undo").hidden = !undo;
	find("message").hidden = false;
	clearTimeout(message_timer);
	message_timer = setTimeout(hideMessage, MESSAGE_TIME);
	find("countdown-ring").getAnimations().forEach((animation) => animation.cancel());
	find("countdown-ring").animate({ strokeDashoffset: [0, 1] }, { duration: MESSAGE_TIME, fill: "forwards" });
}

function hideMessage() {
	clearTimeout(message_timer);
	find("message").hidden = true;
}

async function removeSong(song) {
	const name = open_name;
	if (await changeOpenPlaylist("remove", { file: song.file }) && open_name === name) {
		showMessage("library", `Removed ${song.title}`, () => changeOpenPlaylist("restore", { file: song.file }));
	}
}

async function moveSong(file, position) {
	await changeOpenPlaylist("move", { file, position });
}

async function removeUpcoming(song) {
	if (await changeQueue("remove", { id: song.id })) {
		showMessage("playing", `Removed ${song.title}`, () => changeQueue("restore", { id: song.id }));
	}
}

async function moveUpcoming(id, position) {
	const others = upcoming.songs.filter((song) => song.id !== id);
	await changeQueue("move", { id, after: position ? others[position - 1].id : null });
}

const playlist_list = { rows: "playlist-songs", pane: "library", move: moveSong, remove: removeSong };
const upcoming_list = { rows: "upcoming-songs", pane: "playing", move: moveUpcoming, remove: removeUpcoming };

function startDrag(event, box, list) {
	if (event.button || dragged) {
		return;
	}
	event.preventDefault();
	const handle = event.currentTarget;
	handle.setPointerCapture(event.pointerId);
	const start = box.getBoundingClientRect().top;
	dragged = { box, list, y: event.clientY, grab: event.clientY - start, old_place: findPlace(box) };
	box.classList.add("dragged");
	const follow = (move) => {
		dragged.y = move.clientY;
	};
	const stop = (end) => {
		handle.removeEventListener("pointermove", follow);
		handle.removeEventListener("pointerup", stop);
		handle.removeEventListener("pointercancel", stop);
		endDrag(end.type === "pointerup");
	};
	handle.addEventListener("pointermove", follow);
	handle.addEventListener("pointerup", stop);
	handle.addEventListener("pointercancel", stop);
	requestAnimationFrame(drag);
}

function drag() {
	if (!dragged) {
		return;
	}
	const pane = find(dragged.list.pane);
	const edges = pane.getBoundingClientRect();
	if (dragged.y < edges.top + SCROLL_EDGE) {
		pane.scrollTop -= SCROLL_STEP;
	} else if (dragged.y > edges.bottom - SCROLL_EDGE) {
		pane.scrollTop += SCROLL_STEP;
	}
	placeDragged();
	requestAnimationFrame(drag);
}

function placeDragged() {
	const { box, y, grab } = dragged;
	const top = y - grab;
	box.style.translate = "";
	const findMiddle = (other) => {
		const place = other.getBoundingClientRect();
		return place.top + place.height / 2;
	};
	// The dragged row stays in the page, because moving it would end the drag
	while (box.nextElementSibling && top + box.offsetHeight > findMiddle(box.nextElementSibling)) {
		box.before(box.nextElementSibling);
	}
	while (box.previousElementSibling && top < findMiddle(box.previousElementSibling)) {
		box.after(box.previousElementSibling);
	}
	box.style.translate = `0 ${top - box.getBoundingClientRect().top}px`;
}

async function endDrag(is_done) {
	if (is_done) {
		placeDragged();
	}
	const { box, list, old_place } = dragged;
	const place = findPlace(box);
	dragged = undefined;
	box.classList.remove("dragged");
	box.style.translate = "";
	if (is_done && place !== old_place) {
		await list.move(box.dataset.key, place);
	}
	redrawLists();
}

function findPlace(box) {
	return [...box.parentElement.children].indexOf(box);
}

function redrawLists() {
	shown_playlist = undefined;
	showPlaylist();
	showUpcoming();
}

async function moveWithKeys(event, box, list) {
	const step = { ArrowUp: -1, ArrowDown: 1 }[event.key];
	const position = findPlace(box) + step;
	if (!step || position < 0 || position >= box.parentElement.children.length) {
		return;
	}
	event.preventDefault();
	const { key } = box.dataset;
	await list.move(key, position);
	redrawLists();
	const moved = [...find(list.rows).children].find((other) => other.dataset.key === key);
	moved?.querySelector(".handle").focus();
}

function openNaming(name) {
	old_name = name;
	setText("naming-heading", name ? "Rename playlist" : "New playlist");
	setText("naming-save", name ? "Rename" : "Create");
	setText("naming-problem", "");
	find("naming-problem").hidden = true;
	find("naming-name").value = name || "";
	find("naming").showModal();
	find("naming-name").select();
}

async function saveName() {
	const name = find("naming-name").value.trim();
	try {
		const { name: new_name } = old_name
			? await ask("/api/playlist", { name: old_name, change: "rename", new_name: name })
			: await ask("/api/playlist", { name, change: "create" });
		await update().catch(console.warn);
		find("naming").close();
		openPlaylist(new_name);
	} catch (error) {
		setText("naming-problem", error.message);
		find("naming-problem").hidden = false;
	}
}

async function deleteOpenPlaylist() {
	find("deleting").close();
	if (await changeOpenPlaylist("delete")) {
		closePlaylist();
	}
}

function buildAddingRow(playlist, song) {
	const has_song = hasSong(playlist, song);
	const row = buildRow(song, () => {
		row.disabled = true;
		changeOpenPlaylist(has_song ? "remove" : "add", { file: song.file }).then(showAdding);
	});
	row.ariaPressed = String(has_song);
	row.append(buildIcon(has_song ? "check" : "plus"));
	addCover(row, { file: song.file });
	return row;
}

function showAdding() {
	const playlist = findOpenPlaylist();
	if (!playlist || !is_adding) {
		return;
	}
	setText("adding-heading", `Add to ${playlist.title}`);
	const rows = (adding_search.found.songs || []).map((song) => buildAddingRow(playlist, song));
	find("adding-results").replaceChildren(...addSearchMessages(adding_search, rows));
}

function setAdding(is_on) {
	is_adding = is_on;
	hideMessage();
	clearSearch(adding_search);
	showPlaylist();
	find("library").scrollTop = 0;
	if (is_on) {
		find("adding-search").focus();
	}
}

function connectSearch(input, show) {
	const search = { input, show, text: "", state: "", found: {}, timer: undefined };
	input.addEventListener("input", () => {
		search.text = input.value.trim();
		search.found = {};
		search.state = search.text ? "searching" : "";
		clearTimeout(search.timer);
		search.timer = setTimeout(runSearch, SEARCH_DELAY, search);
		show();
		find("library").scrollTop = 0;
	});
	return search;
}

function clearSearch(search) {
	clearTimeout(search.timer);
	Object.assign(search, { text: "", state: "", found: {} });
	search.input.value = "";
}

async function runSearch(search) {
	const { text } = search;
	if (!text) {
		return;
	}
	let found = {};
	let new_state = "";
	try {
		found = await ask("/api/search", { text });
	} catch (error) {
		console.warn(error);
		new_state = "failed";
	}
	if (text === search.text) {
		search.found = found;
		search.state = new_state;
		search.show();
	}
}

const main_search = connectSearch(find("search"), showResults);
const adding_search = connectSearch(find("adding-search"), showAdding);
const searches = [main_search, adding_search];

for (const button of tabs) {
	button.addEventListener("click", () => {
		tab = button.dataset.tab;
		localStorage.setItem("tab", tab);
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
find("close-playlist").addEventListener("click", closePlaylist);
find("rename").addEventListener("click", () => openNaming(open_name));
find("delete").addEventListener("click", () => {
	setText("deleting-heading", `Delete ${open_name}?`);
	find("deleting").showModal();
});
find("confirm-delete").addEventListener("click", deleteOpenPlaylist);
find("shuffle").addEventListener("click", () => startMusic("play", { selection: findOpenPlaylist().selection }));
find("play-in-order").addEventListener("click", () => startMusic("play_in_order", { selection: findOpenPlaylist().selection }));
find("add-songs").addEventListener("click", () => setAdding(true));
find("close-adding").addEventListener("click", () => setAdding(false));
find("undo").addEventListener("click", () => {
	hideMessage();
	undo();
});
find("naming-form").addEventListener("submit", (event) => {
	event.preventDefault();
	saveName();
});
for (const dialog of document.querySelectorAll("dialog")) {
	dialog.querySelector(".done").addEventListener("click", () => dialog.close());
	dialog.addEventListener("click", (event) => {
		const box = dialog.getBoundingClientRect();
		const is_outside = event.clientY < box.top || event.clientY > box.bottom || event.clientX < box.left || event.clientX > box.right;
		if (event.target === dialog && is_outside) {
			dialog.close();
		}
	});
}

find("switches").replaceChildren(...Object.entries(SCREEN_SWITCHES).map(buildSwitchRow));
find("open-settings").addEventListener("click", () => find("settings").showModal());
find("picker-form").addEventListener("submit", (event) => {
	event.preventDefault();
	pickPlaylist(find("picker-name").value.trim(), "create");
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
showUpcoming();
showState();
document.body.hidden = false;
watch();
