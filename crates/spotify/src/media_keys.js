// Runs in every frame, because the music plays in one that belongs to Spotify, and the keys of the
// keyboard only reach the frame that plays. It passes them on to Kade's page.
for (const [key, command] of [
    ["play", "resume"],
    ["pause", "pause"],
    ["nexttrack", "nextTrack"],
    ["previoustrack", "previousTrack"],
]) {
    navigator.mediaSession?.setActionHandler(key, () => window.top.postMessage({ kadeMediaKey: command }, "*"));
}
