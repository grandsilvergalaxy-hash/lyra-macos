import AppKit
import Foundation
import MediaPlayer

// Command codes matching Rust `crates/lyra-mpris/src/macos.rs`.
private let cmdPlay: Int32 = 1
private let cmdPause: Int32 = 2
private let cmdPlayPause: Int32 = 3
private let cmdStop: Int32 = 4
private let cmdNext: Int32 = 5
private let cmdPrevious: Int32 = 6
private let cmdSetPosition: Int32 = 7

private typealias CommandCallback = @convention(c) (
    _ ctx: UnsafeMutableRawPointer?,
    _ cmd: Int32,
    _ positionMs: UInt64
) -> Void

private final class MediaControlsBridge: @unchecked Sendable {
    static let shared = MediaControlsBridge()

    private let lock = NSLock()
    private var ctx: UnsafeMutableRawPointer?
    private var callback: CommandCallback?
    private var installed = false
    private var enabled = false
    private var artworkImage: MPMediaItemArtwork?
    private var artworkGen: UInt64 = 0
    private var targets: [(command: MPRemoteCommand, target: Any)] = []
    private var lastInfo: [String: Any] = [:]

    func start(ctx: UnsafeMutableRawPointer?, callback: CommandCallback?) {
        lock.lock()
        self.ctx = ctx
        self.callback = callback
        let shouldInstall = !installed
        installed = true
        lock.unlock()

        DispatchQueue.main.async {
            if shouldInstall {
                self.installHandlers()
            }
            self.setCommandsEnabled(false, canNext: false, canPrev: false)
        }
    }

    func stop() {
        lock.lock()
        self.ctx = nil
        self.callback = nil
        self.artworkImage = nil
        self.lastInfo = [:]
        self.enabled = false
        lock.unlock()

        DispatchQueue.main.async {
            let center = MPRemoteCommandCenter.shared()
            for pair in self.targets {
                pair.command.removeTarget(pair.target)
                pair.command.isEnabled = false
            }
            self.targets.removeAll()
            self.lock.lock()
            self.installed = false
            self.lock.unlock()

            let infoCenter = MPNowPlayingInfoCenter.default()
            infoCenter.nowPlayingInfo = nil
            infoCenter.playbackState = .stopped
            _ = center
        }
    }

    func update(
        title: String,
        artist: String,
        album: String,
        positionSecs: Double,
        durationSecs: Double,
        stateCode: Int32,
        canNext: Bool,
        canPrev: Bool
    ) {
        lock.lock()
        let artwork = self.artworkImage
        self.enabled = true
        lock.unlock()

        DispatchQueue.main.async {
            let playbackState: MPNowPlayingPlaybackState
            let rate: Double
            switch stateCode {
            case 1:
                playbackState = .playing
                rate = 1.0
            case 2:
                playbackState = .paused
                rate = 0.0
            case 3:
                playbackState = .stopped
                rate = 0.0
            default:
                playbackState = .unknown
                rate = 0.0
            }

            var info: [String: Any] = [
                MPMediaItemPropertyTitle: title,
                MPMediaItemPropertyArtist: artist,
                MPMediaItemPropertyAlbumTitle: album,
                MPNowPlayingInfoPropertyElapsedPlaybackTime: max(0.0, positionSecs),
                MPNowPlayingInfoPropertyPlaybackRate: rate,
            ]
            if durationSecs > 0.0 {
                info[MPMediaItemPropertyPlaybackDuration] = durationSecs
            }
            if let artwork {
                info[MPMediaItemPropertyArtwork] = artwork
            }

            self.lock.lock()
            self.lastInfo = info
            self.lock.unlock()

            let infoCenter = MPNowPlayingInfoCenter.default()
            infoCenter.nowPlayingInfo = info
            infoCenter.playbackState = playbackState

            self.setCommandsEnabled(true, canNext: canNext, canPrev: canPrev)
        }
    }

    func setArtworkBytes(_ data: Data?) {
        let artwork: MPMediaItemArtwork?
        if let data, !data.isEmpty, let image = NSImage(data: data) {
            let size = image.size
            artwork = MPMediaItemArtwork(boundsSize: size) { _ in image }
        } else {
            artwork = nil
        }

        lock.lock()
        self.artworkGen &+= 1
        let gen = self.artworkGen
        self.artworkImage = artwork
        if let artwork {
            self.lastInfo[MPMediaItemPropertyArtwork] = artwork
        } else {
            self.lastInfo.removeValue(forKey: MPMediaItemPropertyArtwork)
        }
        lock.unlock()

        DispatchQueue.main.async {
            self.lock.lock()
            let active = self.enabled && self.artworkGen == gen
            let info = self.lastInfo
            self.lock.unlock()
            if active {
                MPNowPlayingInfoCenter.default().nowPlayingInfo = info
            }
        }
    }

    func clear() {
        lock.lock()
        self.artworkGen &+= 1
        self.enabled = false
        self.artworkImage = nil
        self.lastInfo = [:]
        lock.unlock()

        DispatchQueue.main.async {
            let infoCenter = MPNowPlayingInfoCenter.default()
            infoCenter.nowPlayingInfo = nil
            infoCenter.playbackState = .stopped
            self.setCommandsEnabled(false, canNext: false, canPrev: false)
        }
    }

    private func emit(_ cmd: Int32, positionMs: UInt64 = 0) {
        lock.lock()
        let ctx = self.ctx
        let cb = self.callback
        lock.unlock()
        cb?(ctx, cmd, positionMs)
    }

    private func installHandlers() {
        let center = MPRemoteCommandCenter.shared()

        func add(_ command: MPRemoteCommand, handler: @escaping (MPRemoteCommandEvent) -> MPRemoteCommandHandlerStatus) {
            let token = command.addTarget(handler: handler)
            targets.append((command, token))
        }

        add(center.playCommand) { [weak self] _ in
            self?.emit(cmdPlay)
            return .success
        }
        add(center.pauseCommand) { [weak self] _ in
            self?.emit(cmdPause)
            return .success
        }
        add(center.togglePlayPauseCommand) { [weak self] _ in
            self?.emit(cmdPlayPause)
            return .success
        }
        add(center.stopCommand) { [weak self] _ in
            self?.emit(cmdStop)
            return .success
        }
        add(center.nextTrackCommand) { [weak self] _ in
            self?.emit(cmdNext)
            return .success
        }
        add(center.previousTrackCommand) { [weak self] _ in
            self?.emit(cmdPrevious)
            return .success
        }
        add(center.changePlaybackPositionCommand) { [weak self] event in
            guard let posEvent = event as? MPChangePlaybackPositionCommandEvent else {
                return .commandFailed
            }
            let ms = UInt64(max(0.0, posEvent.positionTime * 1000.0).rounded())
            self?.emit(cmdSetPosition, positionMs: ms)
            return .success
        }
    }

    private func setCommandsEnabled(_ active: Bool, canNext: Bool, canPrev: Bool) {
        let center = MPRemoteCommandCenter.shared()
        center.playCommand.isEnabled = active
        center.pauseCommand.isEnabled = active
        center.togglePlayPauseCommand.isEnabled = active
        center.stopCommand.isEnabled = active
        center.nextTrackCommand.isEnabled = active && canNext
        center.previousTrackCommand.isEnabled = active && canPrev
        center.changePlaybackPositionCommand.isEnabled = active
    }
}

@_cdecl("lyra_mp_start")
public func lyra_mp_start(
    _ ctx: UnsafeMutableRawPointer?,
    _ callback: @convention(c) (UnsafeMutableRawPointer?, Int32, UInt64) -> Void
) {
    MediaControlsBridge.shared.start(ctx: ctx, callback: callback)
}

@_cdecl("lyra_mp_update")
public func lyra_mp_update(
    _ titlePtr: UnsafePointer<CChar>?,
    _ artistPtr: UnsafePointer<CChar>?,
    _ albumPtr: UnsafePointer<CChar>?,
    _ positionSecs: Double,
    _ durationSecs: Double,
    _ stateCode: Int32,
    _ canNext: Bool,
    _ canPrev: Bool
) {
    let title = titlePtr.map { String(cString: $0) } ?? ""
    let artist = artistPtr.map { String(cString: $0) } ?? ""
    let album = albumPtr.map { String(cString: $0) } ?? ""
    MediaControlsBridge.shared.update(
        title: title,
        artist: artist,
        album: album,
        positionSecs: positionSecs,
        durationSecs: durationSecs,
        stateCode: stateCode,
        canNext: canNext,
        canPrev: canPrev
    )
}

@_cdecl("lyra_mp_set_artwork")
public func lyra_mp_set_artwork(
    _ bytesPtr: UnsafePointer<UInt8>?,
    _ len: Int
) {
    if let bytesPtr, len > 0 {
        let data = Data(bytes: bytesPtr, count: len)
        MediaControlsBridge.shared.setArtworkBytes(data)
    } else {
        MediaControlsBridge.shared.setArtworkBytes(nil)
    }
}

@_cdecl("lyra_mp_clear")
public func lyra_mp_clear() {
    MediaControlsBridge.shared.clear()
}

@_cdecl("lyra_mp_stop")
public func lyra_mp_stop() {
    MediaControlsBridge.shared.stop()
}
