function run(argv) {
    let spotify;
    try {
        spotify = Application("com.spotify.client");
    } catch (error) {
        return "null";
    }
    // Every other request would start Spotify.
    if (!spotify.running()) return "null";

    switch (argv[0]) {
        case "play_pause":
            spotify.playpause();
            break;
        case "next":
            spotify.nextTrack();
            break;
        case "previous":
            spotify.previousTrack();
            break;
        case "seek":
            spotify.playerPosition = Number(argv[1]);
            break;
        case "toggle_shuffle":
            spotify.shuffling = !spotify.shuffling();
            break;
    }

    const state = spotify.playerState();
    if (state === "stopped") return "null";
    const track = spotify.currentTrack;
    return JSON.stringify({
        is_playing: state === "playing",
        is_shuffling: spotify.shuffling(),
        position_seconds: spotify.playerPosition(),
        duration_milliseconds: track.duration(),
        uri: track.id(),
        name: track.name(),
        artist: track.artist(),
        album: track.album(),
        cover_url: track.artworkUrl(),
    });
}
