import AppKit
import Combine
import Foundation
import MusicKit

// Synchronous bridge helpers: Lyra's Catalog and Playback traits are blocking,
// and lyra-app runs them off the UI thread.
private final class BoxResult<T>: @unchecked Sendable {
    var value: T
    init(_ value: T) { self.value = value }
}

private func runBlocking<T: Sendable>(_ operation: @escaping @Sendable () async -> T) -> T {
    let sem = DispatchSemaphore(value: 0)
    let box = BoxResult<T?>(nil)
    Task.detached(priority: .userInitiated) {
        let result = await operation()
        box.value = result
        sem.signal()
    }
    sem.wait()
    return box.value!
}

private func dupCString(_ string: String) -> UnsafeMutablePointer<CChar> {
    return strdup(string)!
}

private func jsonString(_ object: Any) -> String {
    guard JSONSerialization.isValidJSONObject(object),
          let data = try? JSONSerialization.data(withJSONObject: object, options: []),
          let str = String(data: data, encoding: .utf8) else {
        return "{\"error\":\"JSON encoding failed\"}"
    }
    return str
}

private func errorString(_ message: String) -> String {
    return jsonString(["error": message])
}

private func jsonCString(_ object: Any) -> UnsafeMutablePointer<CChar> {
    return dupCString(jsonString(object))
}

private func errorJSON(_ message: String) -> UnsafeMutablePointer<CChar> {
    return dupCString(errorString(message))
}

// Retain MusicKit Artwork objects in-memory so `musicKit://artwork/transient/...`
// URLs remain backed and resolvable when Rust fetches them asynchronously.
private final class ArtworkStore: @unchecked Sendable {
    static let shared = ArtworkStore()
    private let lock = NSLock()
    private var entries: [String: (artwork: Artwork, url: URL)] = [:]
    private let maxEntries = 2048

    func store(_ artwork: Artwork, url: URL) -> String {
        let key = url.absoluteString
        lock.lock()
        defer { lock.unlock() }
        if entries.count >= maxEntries {
            entries.removeAll(keepingCapacity: true)
        }
        entries[key] = (artwork, url)
        return key
    }

    func lookup(_ key: String) -> (artwork: Artwork, url: URL)? {
        lock.lock()
        defer { lock.unlock() }
        return entries[key]
    }
}

private func artworkTemplateURL(_ artwork: Artwork?) -> String? {
    guard let artwork, let url = artwork.url(width: 600, height: 600) else { return nil }
    return ArtworkStore.shared.store(artwork, url: url)
}

private func hasCatalogId(_ song: Song) -> Bool {
    guard let pp = song.playParameters,
          let data = try? JSONEncoder().encode(pp),
          let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
        return false
    }
    return obj["catalogId"] != nil
}

private func encodeAudioVariants(_ variants: [MusicKit.AudioVariant]?) -> [String] {
    guard #available(macOS 14.2, *), let variants, !variants.isEmpty else {
        return []
    }
    var out: [String] = []
    for variant in variants {
        switch variant {
        case .lossless:
            out.append("lossless")
        case .highResolutionLossless:
            out.append("hi-res-lossless")
        case .dolbyAtmos:
            out.append("dolby-atmos")
        case .dolbyAudio:
            out.append("dolby-audio")
        case .spatialAudio:
            out.append("spatial-audio")
        case .lossyStereo:
            out.append("lossy-stereo")
        @unknown default:
            break
        }
    }
    return out
}

private func encodeSong(_ song: Song, fallbackAlbum: String? = nil, fallbackAlbumId: String? = nil) -> [String: Any] {
    var dict: [String: Any] = [
        "id": song.id.rawValue,
        "title": song.title,
        "artist": song.artistName,
        "album": song.albumTitle ?? fallbackAlbum ?? "",
        "duration_ms": song.duration.map { UInt64(max(0, ($0 * 1000.0).rounded())) } ?? 0,
        "explicit": song.contentRating == .explicit,
        "has_catalog_id": hasCatalogId(song),
    ]
    if let albumId = fallbackAlbumId {
        dict["album_id"] = albumId
    }
    if let trackNumber = song.trackNumber {
        dict["track_number"] = trackNumber
    }
    if let discNumber = song.discNumber {
        dict["disc_number"] = discNumber
    }
    if let url = artworkTemplateURL(song.artwork) {
        dict["artwork_url"] = url
    }
    if let added = song.libraryAddedDate {
        dict["date_added"] = ISO8601DateFormatter().string(from: added)
    }
    if #available(macOS 14.2, *) {
        let variants = encodeAudioVariants(song.audioVariants)
        if !variants.isEmpty {
            dict["audio_variants"] = variants
        }
    }
    return dict
}

private func encodeAlbum(_ album: Album, includeTracks: Bool = false) -> [String: Any] {
    var dict: [String: Any] = [
        "id": album.id.rawValue,
        "title": album.title,
        "artist": album.artistName,
        "explicit": album.contentRating == .explicit,
        "track_count": album.trackCount,
    ]
    if let url = artworkTemplateURL(album.artwork) {
        dict["artwork_url"] = url
    }
    if let release = album.releaseDate {
        let cal = Calendar(identifier: .gregorian)
        dict["release_year"] = cal.component(.year, from: release)
        dict["release_date"] = ISO8601DateFormatter().string(from: release)
    }
    if let notes = album.editorialNotes?.standard {
        dict["editorial_notes"] = notes
    }
    if includeTracks, let tracks = album.tracks {
        var encoded: [[String: Any]] = []
        var sharedVariants: Set<String>?
        for track in tracks {
            if case .song(let song) = track {
                let songDict = encodeSong(song, fallbackAlbum: album.title, fallbackAlbumId: album.id.rawValue)
                let vs = Set((songDict["audio_variants"] as? [String]) ?? [])
                sharedVariants = sharedVariants.map { $0.intersection(vs) } ?? vs
                encoded.append(songDict)
            }
        }
        dict["tracks"] = encoded
        if let shared = sharedVariants, !shared.isEmpty {
            dict["audio_variants"] = Array(shared).sorted()
        }
    }
    return dict
}

private func encodeArtist(_ artist: Artist) -> [String: Any] {
    var dict: [String: Any] = [
        "id": artist.id.rawValue,
        "name": artist.name,
    ]
    if let url = artworkTemplateURL(artist.artwork) {
        dict["artwork_url"] = url
    }
    return dict
}

private func encodePlaylist(_ playlist: Playlist, includeTracks: Bool = false) -> [String: Any] {
    var dict: [String: Any] = [
        "id": playlist.id.rawValue,
        "name": playlist.name,
        "curator": playlist.curatorName ?? "",
    ]
    if let desc = playlist.standardDescription {
        dict["description"] = desc
    }
    if let url = artworkTemplateURL(playlist.artwork) {
        dict["artwork_url"] = url
    }
    if includeTracks, let tracks = playlist.tracks {
        var encoded: [[String: Any]] = []
        for track in tracks {
            if case .song(let song) = track {
                encoded.append(encodeSong(song))
            }
        }
        dict["tracks"] = encoded
    }
    return dict
}

// Tracks the last error message from playback commands, suppresses premature
// `.paused`/`.stopped` reports while a new play request is transitioning, and
// guards against rapid superseded calls racing inside ApplicationMusicPlayer.
private final class PlaybackMeta: @unchecked Sendable {
    static let shared = PlaybackMeta()
    private let lock = NSLock()
    var lastError: String?
    var lastTrackId: String?
    var lastDurationMs: UInt64 = 0
    var playGen: UInt64 = 0
    var isStartingPlay: Bool = false

    func nextPlayGen(startingPlay: Bool = false) -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        playGen &+= 1
        lastError = nil
        isStartingPlay = startingPlay
        return playGen
    }

    func isCurrentPlayGen(_ gen: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return playGen == gen
    }

    func clearStartingPlay(gen: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        if playGen == gen {
            isStartingPlay = false
        }
    }

    func bumpPlayGen() {
        lock.lock()
        defer { lock.unlock() }
        playGen &+= 1
        isStartingPlay = false
    }

    func set(trackId: String?, durationMs: UInt64, error: String?) {
        lock.lock()
        defer { lock.unlock() }
        lastTrackId = trackId
        lastDurationMs = durationMs
        lastError = error
        isStartingPlay = false
    }

    func setError(_ error: String?) {
        lock.lock()
        defer { lock.unlock() }
        lastError = error
        isStartingPlay = false
    }

    func setErrorIfCurrent(gen: UInt64, error: String?) {
        lock.lock()
        defer { lock.unlock() }
        if playGen == gen {
            lastError = error
            isStartingPlay = false
        }
    }

    func setIfCurrent(gen: UInt64, trackId: String?, durationMs: UInt64, error: String?) {
        lock.lock()
        defer { lock.unlock() }
        if playGen == gen {
            lastTrackId = trackId
            lastDurationMs = durationMs
            lastError = error
            isStartingPlay = false
        }
    }

    func snapshot() -> (trackId: String?, durationMs: UInt64, error: String?, isStartingPlay: Bool) {
        lock.lock()
        defer { lock.unlock() }
        return (lastTrackId, lastDurationMs, lastError, isStartingPlay)
    }
}

// Event-driven wait for ApplicationMusicPlayer to leave its transitional `.paused`/`.stopped`
// state right after `play()` returns. Uses Combine's `state.objectWillChange` with bounded
// timeout and cancellation via `playGen` — no fixed delays and no repeated `play()` calls.
private final class ResumeOnce: @unchecked Sendable {
    private let lock = NSLock()
    private var done = false
    private var cancellable: AnyCancellable?
    private let continuation: CheckedContinuation<Void, Never>

    init(_ continuation: CheckedContinuation<Void, Never>) {
        self.continuation = continuation
    }

    func setCancellable(_ c: AnyCancellable) {
        lock.lock()
        let alreadyDone = done
        if !alreadyDone {
            cancellable = c
        }
        lock.unlock()
        if alreadyDone {
            c.cancel()
        }
    }

    func finish() {
        lock.lock()
        guard !done else {
            lock.unlock()
            return
        }
        done = true
        let c = cancellable
        cancellable = nil
        lock.unlock()
        c?.cancel()
        continuation.resume()
    }
}

private func waitForPlayingTransition(gen: UInt64, timeoutSecs: TimeInterval = 2.0) async {
    let player = ApplicationMusicPlayer.shared
    if player.state.playbackStatus == .playing || !PlaybackMeta.shared.isCurrentPlayGen(gen) {
        return
    }
    await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
        let once = ResumeOnce(cont)
        let cancellable = player.state.objectWillChange.sink { _ in
            DispatchQueue.main.async {
                if player.state.playbackStatus == .playing || !PlaybackMeta.shared.isCurrentPlayGen(gen) {
                    once.finish()
                }
            }
        }
        once.setCancellable(cancellable)
        // Re-check after subscribing to close any race between the pre-check and sink setup.
        if player.state.playbackStatus == .playing || !PlaybackMeta.shared.isCurrentPlayGen(gen) {
            once.finish()
            return
        }
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + timeoutSecs) {
            once.finish()
        }
    }
}

private func prepareAndPlay(
    queue: ApplicationMusicPlayer.Queue,
    song: Song,
    trackId: String,
    durationFallbackMs: UInt64,
    startMs: UInt64,
    gen: UInt64,
    errorSuffix: String = ""
) async -> String? {
    do {
        guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
            return nil
        }
        let player = ApplicationMusicPlayer.shared
        player.queue = queue
        try await player.prepareToPlay()
        guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
            return nil
        }
        if startMs > 0 {
            player.playbackTime = Double(startMs) / 1000.0
        }
        try await player.play()
        guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
            return nil
        }
        await waitForPlayingTransition(gen: gen)
        guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
            return nil
        }
        let dur = song.duration.map { UInt64(max(0, ($0 * 1000.0).rounded())) } ?? durationFallbackMs
        PlaybackMeta.shared.setIfCurrent(gen: gen, trackId: trackId, durationMs: dur, error: nil)
        return nil
    } catch {
        guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
            return nil
        }
        let msg = formatPlaybackError(error, song: song) + errorSuffix
        PlaybackMeta.shared.setErrorIfCurrent(gen: gen, error: msg)
        return msg
    }
}

private func mapAuthStatus(_ status: MusicAuthorization.Status) -> Int32 {
    switch status {
    case .notDetermined: return 0
    case .denied: return 1
    case .restricted: return 2
    case .authorized: return 3
    @unknown default: return 0
    }
}

@_cdecl("lyra_mk_free_string")
public func lyra_mk_free_string(_ ptr: UnsafeMutablePointer<CChar>?) {
    if let ptr {
        free(ptr)
    }
}

@_cdecl("lyra_mk_free_bytes")
public func lyra_mk_free_bytes(_ ptr: UnsafeMutablePointer<UInt8>?) {
    if let ptr {
        free(ptr)
    }
}

@_cdecl("lyra_mk_fetch_artwork")
public func lyra_mk_fetch_artwork(
    _ urlPtr: UnsafePointer<CChar>?,
    _ outLen: UnsafeMutablePointer<Int>?
) -> UnsafeMutablePointer<UInt8>? {
    guard let urlPtr, let outLen else { return nil }
    outLen.pointee = 0
    let raw = String(cString: urlPtr)
    guard let parsed = URL(string: raw),
          parsed.scheme?.lowercased() == "musickit",
          parsed.host?.lowercased() == "artwork" else {
        return nil
    }
    let retained = ArtworkStore.shared.lookup(raw)
    let url = retained?.url ?? parsed
    let bytes: Data? = runBlocking {
        do {
            // Keep the Artwork object alive across the entire async fetch.
            let _keepAlive = retained?.artwork
            let (data, _) = try await URLSession.shared.data(from: url)
            _ = _keepAlive
            if data.isEmpty || data.count > 10 * 1024 * 1024 {
                return nil
            }
            // MusicKit transient artwork returns large (~2.4 MB) 600x600 PNGs.
            // Re-encode to JPEG (~230-550 KB) for faster decoding and smaller cache footprint.
            if let rep = NSBitmapImageRep(data: data),
               let jpg = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.85]),
               !jpg.isEmpty {
                return jpg
            }
            return data
        } catch {
            return nil
        }
    }
    guard let bytes, !bytes.isEmpty else { return nil }
    guard let buf = malloc(bytes.count)?.assumingMemoryBound(to: UInt8.self) else {
        return nil
    }
    bytes.copyBytes(to: buf, count: bytes.count)
    outLen.pointee = bytes.count
    return buf
}

@_cdecl("lyra_mk_auth_status")
public func lyra_mk_auth_status() -> Int32 {
    return mapAuthStatus(MusicAuthorization.currentStatus)
}

@_cdecl("lyra_mk_authorize")
public func lyra_mk_authorize() -> Int32 {
    return runBlocking {
        mapAuthStatus(await MusicAuthorization.request())
    }
}

@_cdecl("lyra_mk_subscription_json")
public func lyra_mk_subscription_json() -> UnsafeMutablePointer<CChar> {
    let result: String = runBlocking {
        do {
            let sub = try await MusicSubscription.current
            return jsonString([
                "can_play_catalog": sub.canPlayCatalogContent,
                "can_become_subscriber": sub.canBecomeSubscriber,
                "has_cloud_library": sub.hasCloudLibraryEnabled,
            ])
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_songs_json")
public func lyra_mk_library_songs_json(_ limit: Int32, _ offset: Int32) -> UnsafeMutablePointer<CChar> {
    let lim = max(1, Int(limit))
    let off = max(0, Int(offset))
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Song>()
            req.limit = lim
            req.offset = off
            let resp = try await req.response()
            let items = resp.items.map { encodeSong($0) }
            return jsonString([
                "items": items,
                "has_more": resp.items.count >= lim,
            ])
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_albums_json")
public func lyra_mk_library_albums_json(_ limit: Int32, _ offset: Int32) -> UnsafeMutablePointer<CChar> {
    let lim = max(1, Int(limit))
    let off = max(0, Int(offset))
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Album>()
            req.limit = lim
            req.offset = off
            let resp = try await req.response()
            let items = resp.items.map { encodeAlbum($0, includeTracks: false) }
            return jsonString([
                "items": items,
                "has_more": resp.items.count >= lim,
            ])
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_album_json")
public func lyra_mk_library_album_json(_ idPtr: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar> {
    guard let idPtr else { return errorJSON("missing album id") }
    let targetId = String(cString: idPtr)
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Album>()
            req.filter(matching: \.id, equalTo: MusicItemID(targetId))
            req.limit = 1
            let resp = try await req.response()
            guard let album = resp.items.first else {
                return errorString("not_found")
            }
            let detailed = try await album.with([.tracks])
            return jsonString(encodeAlbum(detailed, includeTracks: true))
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_artists_json")
public func lyra_mk_library_artists_json(_ limit: Int32, _ offset: Int32) -> UnsafeMutablePointer<CChar> {
    let lim = max(1, Int(limit))
    let off = max(0, Int(offset))
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Artist>()
            req.limit = lim
            req.offset = off
            let resp = try await req.response()
            let items = resp.items.map { encodeArtist($0) }
            return jsonString([
                "items": items,
                "has_more": resp.items.count >= lim,
            ])
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_artist_json")
public func lyra_mk_library_artist_json(_ idPtr: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar> {
    guard let idPtr else { return errorJSON("missing artist id") }
    let targetId = String(cString: idPtr)
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Artist>()
            req.filter(matching: \.id, equalTo: MusicItemID(targetId))
            req.limit = 1
            let resp = try await req.response()
            guard let artist = resp.items.first else {
                return errorString("not_found")
            }
            let detailed = try await artist.with([.albums])
            var dict = encodeArtist(detailed)
            if let albums = detailed.albums {
                dict["albums"] = albums.map { encodeAlbum($0, includeTracks: false) }
            }
            return jsonString(dict)
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_playlists_json")
public func lyra_mk_library_playlists_json(_ limit: Int32, _ offset: Int32) -> UnsafeMutablePointer<CChar> {
    let lim = max(1, Int(limit))
    let off = max(0, Int(offset))
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Playlist>()
            req.limit = lim
            req.offset = off
            let resp = try await req.response()
            let items = resp.items.map { encodePlaylist($0, includeTracks: false) }
            return jsonString([
                "items": items,
                "has_more": resp.items.count >= lim,
            ])
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

@_cdecl("lyra_mk_library_playlist_json")
public func lyra_mk_library_playlist_json(_ idPtr: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar> {
    guard let idPtr else { return errorJSON("missing playlist id") }
    let targetId = String(cString: idPtr)
    let result: String = runBlocking {
        do {
            var req = MusicLibraryRequest<Playlist>()
            req.filter(matching: \.id, equalTo: MusicItemID(targetId))
            req.limit = 1
            let resp = try await req.response()
            guard let playlist = resp.items.first else {
                return errorString("not_found")
            }
            let detailed = try await playlist.with([.tracks])
            return jsonString(encodePlaylist(detailed, includeTracks: true))
        } catch {
            return errorString(error.localizedDescription)
        }
    }
    return dupCString(result)
}

private func formatPlaybackError(_ error: Error, song: Song) -> String {
    let ns = error as NSError
    if ns.domain == "MPMusicPlayerControllerErrorDomain" && ns.code == 6 {
        let variantsEmpty = (song.audioVariants ?? []).isEmpty
        let suffix = variantsEmpty
            ? "This track has no Apple Music streaming variants (it may be an uploaded or unmatched iCloud file that is not downloaded locally)."
            : "This track may be an uploaded/matched iCloud file that is not downloaded locally, or temporarily unavailable for streaming via ApplicationMusicPlayer."
        return "Unable to prepare \"\(song.title)\" for playback. \(suffix)"
    }
    return error.localizedDescription
}

@_cdecl("lyra_mk_play_song")
public func lyra_mk_play_song(_ idPtr: UnsafePointer<CChar>?, _ startMs: UInt64) -> UnsafeMutablePointer<CChar>? {
    guard let idPtr else { return dupCString("missing song id") }
    let targetId = String(cString: idPtr)
    let gen = PlaybackMeta.shared.nextPlayGen(startingPlay: true)
    let errMsg: String? = runBlocking {
        do {
            var req = MusicLibraryRequest<Song>()
            req.filter(matching: \.id, equalTo: MusicItemID(targetId))
            req.limit = 1
            let resp = try await req.response()
            guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
                return nil
            }
            guard let song = resp.items.first else {
                let msg = "Track \"\(targetId)\" is not in your Apple Music library. Playing arbitrary catalog tracks requires a MusicKit developer token."
                PlaybackMeta.shared.setErrorIfCurrent(gen: gen, error: msg)
                return msg
            }
            return await prepareAndPlay(
                queue: [song],
                song: song,
                trackId: song.id.rawValue,
                durationFallbackMs: 0,
                startMs: startMs,
                gen: gen
            )
        } catch {
            guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
                return nil
            }
            let msg = error.localizedDescription
            PlaybackMeta.shared.setErrorIfCurrent(gen: gen, error: msg)
            return msg
        }
    }
    return errMsg.map(dupCString)
}

@_cdecl("lyra_mk_play_catalog_song")
public func lyra_mk_play_catalog_song(
    _ catalogIdPtr: UnsafePointer<CChar>?,
    _ titlePtr: UnsafePointer<CChar>?,
    _ artistPtr: UnsafePointer<CChar>?,
    _ albumPtr: UnsafePointer<CChar>?,
    _ durationMs: UInt64,
    _ startMs: UInt64
) -> UnsafeMutablePointer<CChar>? {
    guard let catalogIdPtr else { return dupCString("missing catalog song id") }
    let catalogId = String(cString: catalogIdPtr)
    guard !catalogId.isEmpty, catalogId.allSatisfy({ $0.isASCII && $0.isNumber }) else {
        return dupCString("invalid catalog song id")
    }
    let title = titlePtr.map { String(cString: $0) } ?? ""
    let artist = artistPtr.map { String(cString: $0) } ?? ""
    let album = albumPtr.map { String(cString: $0) } ?? ""
    let songJSON: [String: Any] = [
        "id": catalogId,
        "type": "songs",
        "attributes": [
            "name": title,
            "artistName": artist,
            "albumName": album,
            "durationInMillis": durationMs,
            "playParams": [
                "id": catalogId,
                "kind": "song",
            ],
        ],
    ]
    let song: Song
    do {
        let data = try JSONSerialization.data(withJSONObject: songJSON)
        song = try JSONDecoder().decode(Song.self, from: data)
    } catch {
        let msg = "Failed to decode catalog song metadata: \(error.localizedDescription)"
        PlaybackMeta.shared.setError(msg)
        return dupCString(msg)
    }
    let gen = PlaybackMeta.shared.nextPlayGen(startingPlay: true)
    let errMsg: String? = runBlocking {
        await prepareAndPlay(
            queue: [song],
            song: song,
            trackId: catalogId,
            durationFallbackMs: durationMs,
            startMs: startMs,
            gen: gen,
            errorSuffix: " You can enable Music.app playback fallback in Settings if needed."
        )
    }
    return errMsg.map(dupCString)
}

@_cdecl("lyra_mk_play_queue")
public func lyra_mk_play_queue(
    _ idsJSONPtr: UnsafePointer<CChar>?,
    _ startIndex: Int32,
    _ startMs: UInt64
) -> UnsafeMutablePointer<CChar>? {
    guard let idsJSONPtr,
          let data = String(cString: idsJSONPtr).data(using: .utf8),
          let ids = try? JSONDecoder().decode([String].self, from: data),
          !ids.isEmpty else {
        return dupCString("missing or invalid queue song IDs")
    }
    let idx = max(0, min(Int(startIndex), ids.count - 1))
    let gen = PlaybackMeta.shared.nextPlayGen(startingPlay: true)
    let errMsg: String? = runBlocking {
        var resolved: [Song] = []
        for songId in ids {
            guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
                return nil
            }
            var req = MusicLibraryRequest<Song>()
            req.filter(matching: \.id, equalTo: MusicItemID(songId))
            req.limit = 1
            if let resp = try? await req.response(), let song = resp.items.first {
                resolved.append(song)
            }
        }
        guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
            return nil
        }
        guard !resolved.isEmpty else {
            let msg = "No matching library tracks were found for this queue."
            PlaybackMeta.shared.setErrorIfCurrent(gen: gen, error: msg)
            return msg
        }
        let startSong = resolved[min(idx, resolved.count - 1)]
        return await prepareAndPlay(
            queue: ApplicationMusicPlayer.Queue(for: resolved, startingAt: startSong),
            song: startSong,
            trackId: startSong.id.rawValue,
            durationFallbackMs: 0,
            startMs: startMs,
            gen: gen
        )
    }
    return errMsg.map(dupCString)
}

@_cdecl("lyra_mk_pause")
public func lyra_mk_pause() {
    PlaybackMeta.shared.bumpPlayGen()
    ApplicationMusicPlayer.shared.pause()
}

@_cdecl("lyra_mk_resume")
public func lyra_mk_resume() -> UnsafeMutablePointer<CChar>? {
    let gen = PlaybackMeta.shared.nextPlayGen()
    let errMsg: String? = runBlocking {
        do {
            guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
                return nil
            }
            try await ApplicationMusicPlayer.shared.play()
            PlaybackMeta.shared.setErrorIfCurrent(gen: gen, error: nil)
            return nil
        } catch {
            guard PlaybackMeta.shared.isCurrentPlayGen(gen) else {
                return nil
            }
            let msg = error.localizedDescription
            PlaybackMeta.shared.setErrorIfCurrent(gen: gen, error: msg)
            return msg
        }
    }
    return errMsg.map(dupCString)
}

@_cdecl("lyra_mk_stop")
public func lyra_mk_stop() {
    PlaybackMeta.shared.bumpPlayGen()
    ApplicationMusicPlayer.shared.stop()
    PlaybackMeta.shared.set(trackId: nil, durationMs: 0, error: nil)
}

@_cdecl("lyra_mk_seek")
public func lyra_mk_seek(_ positionMs: UInt64) {
    ApplicationMusicPlayer.shared.playbackTime = Double(positionMs) / 1000.0
}

@_cdecl("lyra_mk_status_json")
public func lyra_mk_status_json() -> UnsafeMutablePointer<CChar> {
    let player = ApplicationMusicPlayer.shared
    let meta = PlaybackMeta.shared.snapshot()
    let state: String
    if meta.error != nil && player.state.playbackStatus != .playing {
        state = "error"
    } else if meta.isStartingPlay && (player.state.playbackStatus == .paused || player.state.playbackStatus == .stopped) {
        state = "loading"
    } else {
        switch player.state.playbackStatus {
        case .playing:
            state = "playing"
        case .paused:
            state = "paused"
        case .stopped:
            state = meta.trackId == nil ? "idle" : "stopped"
        case .seekingForward, .seekingBackward:
            state = "playing"
        case .interrupted:
            state = "paused"
        @unknown default:
            state = "idle"
        }
    }
    let posSec = player.playbackTime
    let positionMs = posSec.isFinite && posSec >= 0 ? UInt64((posSec * 1000.0).rounded()) : 0
    var currentTrackId = meta.trackId
    var currentDurationMs = meta.durationMs
    if let entry = player.queue.currentEntry, case .song(let song) = entry.item {
        currentTrackId = song.id.rawValue
        if let d = song.duration {
            currentDurationMs = UInt64(max(0, (d * 1000.0).rounded()))
        }
    }
    var dict: [String: Any] = [
        "state": state,
        "position_ms": positionMs,
        "duration_ms": currentDurationMs,
    ]
    if let trackId = currentTrackId {
        dict["track_id"] = trackId
    }
    if let error = meta.error {
        dict["error"] = error
    }
    return jsonCString(dict)
}
