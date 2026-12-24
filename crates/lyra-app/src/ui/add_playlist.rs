//! Add to Playlist: user library playlists, newest first, with pins kept in
//! front. Playlists Apple marks `canEdit: false` stay in the list and do not
//! accept songs. Favorite Songs is one of those even when `canEdit` is missing
//! or true: it is Apple's own list.

use std::collections::HashMap;
use std::rc::Rc;

use lyra_core::{Playlist, Track};
use rune::{col, text};

use crate::app::Lyra;
use crate::theme::{self, Theme};

use super::kit;
use super::playlists::is_favorite_songs;

/// The in-app Add to Playlist menu and the songs it will append.
#[derive(Clone, Debug)]
pub struct AddPlaylistMenu {
    pub anchor: String,
    pub tracks: Vec<Track>,
}

pub struct AddRow {
    pub id: String,
    pub title: String,
    pub enabled: bool,
}

/// Whether songs can be appended. Favorite Songs is excluded by name as well
/// as by `canEdit`, and a row still waiting on create is not a real id yet.
pub fn can_add(playlist: &Playlist) -> bool {
    playlist.is_library
        && playlist.can_edit
        && !playlist.id.starts_with("pending-playlist-")
        && !is_favorite_songs(playlist)
}

/// "Add to New Playlist…" when several songs are going in, "New Playlist…" for one.
pub fn new_playlist_label(count: usize) -> &'static str {
    if count > 1 {
        "Add to New Playlist…"
    } else {
        "New Playlist…"
    }
}

/// Pins in pin order, then the other library playlists newest `dateAdded` first.
/// Playlists with no date stay in library order after the dated ones.
pub fn rows(s: &Lyra) -> Vec<AddRow> {
    let Some(list) = s.lib_playlists.ready() else {
        return Vec::new();
    };
    let pin_pos: HashMap<&str, usize> = s
        .pinned_playlists
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut indexed: Vec<(usize, &Playlist)> = list
        .iter()
        .enumerate()
        .filter(|(_, playlist)| playlist.is_library && !playlist.id.is_empty())
        .collect();
    indexed.sort_by(|(ia, a), (ib, b)| {
        match (pin_pos.get(a.id.as_str()), pin_pos.get(b.id.as_str())) {
            (Some(pa), Some(pb)) => pa.cmp(pb),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.date_added.cmp(&a.date_added).then_with(|| ia.cmp(ib)),
        }
    });
    indexed
        .into_iter()
        .map(|(_, playlist)| AddRow {
            id: playlist.id.clone(),
            title: playlist.title.clone(),
            enabled: can_add(playlist),
        })
        .collect()
}

/// The in-app menu. Native menus use the same rows as a submenu.
pub fn menu(s: &Lyra, open: &AddPlaylistMenu, t: Theme) -> rune::El {
    let tracks = Rc::new(open.tracks.clone());
    let new_tracks = Rc::clone(&tracks);
    let can_edit_any = s.be.catalog.can_edit_playlists();
    let mut list = col()
        .key("add-pl-items")
        .w(260.0)
        .max_h(440.0)
        .px(5.0)
        .py(5.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text("Add to Playlist")
                .key("add-pl-title")
                .font(theme::TINY)
                .color(t.text3)
                .px(10.0)
                .pt(4.0)
                .pb(if can_edit_any { 6.0 } else { 2.0 }),
        );
    if !can_edit_any {
        list = list.child(
            text("Unavailable via native macOS MusicKit without a paid developer token. Edit playlists in Music.app.")
                .key("add-pl-unavailable-note")
                .font(theme::TINY)
                .color(t.text3)
                .wrap()
                .px(10.0)
                .pb(6.0),
        );
    }
    list = list.child(kit::menu_row(
        "add-pl-new",
        new_playlist_label(open.tracks.len()),
        can_edit_any,
        28.0,
        None,
        t,
        move |s: &mut Lyra, _| s.open_new_playlist((*new_tracks).clone()),
    ));
    let playlist_rows = rows(s);
    if !playlist_rows.is_empty() {
        list = list.child(kit::padded_divider(8.0, 4.0, t.sep, t).key("add-pl-sep"));
    }
    for row in playlist_rows {
        let id = row.id;
        let row_tracks = Rc::clone(&tracks);
        list = list.child(kit::menu_row(
            &format!("add-pl-{id}"),
            &row.title,
            row.enabled,
            28.0,
            None,
            t,
            move |s: &mut Lyra, _| {
                s.add_playlist = None;
                s.add_tracks_to_playlist(&id, (*row_tracks).clone());
            },
        ));
    }
    kit::menu_popover(
        list,
        "add-pl",
        Some("Add to Playlist"),
        open.anchor.clone(),
        t,
        Lyra::close_add_playlist,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Load, Lyra, Saved};
    use crate::backend::Backend;
    use lyra_core::Playlist;

    fn playlist(id: &str, title: &str, can_edit: bool, date: Option<&str>) -> Playlist {
        Playlist {
            id: id.into(),
            title: title.into(),
            is_library: true,
            can_edit,
            date_added: date.map(str::to_string),
            ..Playlist::default()
        }
    }

    #[test]
    fn rows_pin_first_then_newest_and_disable_what_cannot_be_edited() {
        let mut lyra = Lyra::new(Backend::mock(), Saved::default());
        lyra.lib_playlists = Load::Ready(vec![
            playlist("old", "Older", true, Some("2024-01-01T00:00:00Z")),
            playlist("mine", "Mine", true, Some("2026-02-01T00:00:00Z")),
            playlist("chill", "Piano Chill", false, Some("2026-12-01T00:00:00Z")),
            playlist("fav", "Favorite Songs", true, Some("2026-08-01T00:00:00Z")),
            playlist("cat", "Catalog Mix", true, Some("2026-12-02T00:00:00Z")),
            playlist("pending-playlist-1", "Still Saving", true, None),
        ]);
        if let Load::Ready(list) = &mut lyra.lib_playlists {
            list[4].is_library = false;
        }
        lyra.toggle_playlist_pin("old");
        let got: Vec<_> = rows(&lyra)
            .into_iter()
            .map(|row| (row.title, row.enabled))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Older".into(), true),
                ("Piano Chill".into(), false),
                ("Favorite Songs".into(), false),
                ("Mine".into(), true),
                ("Still Saving".into(), false),
            ]
        );
        assert!(got.iter().all(|(title, _)| title != "Catalog Mix"));
    }

    #[test]
    fn new_playlist_label_names_the_multi_song_action() {
        assert_eq!(new_playlist_label(0), "New Playlist…");
        assert_eq!(new_playlist_label(1), "New Playlist…");
        assert_eq!(new_playlist_label(2), "Add to New Playlist…");
        assert_eq!(new_playlist_label(12), "Add to New Playlist…");
    }

    #[test]
    fn read_only_catalog_disables_new_playlist_and_explains_why() {
        use std::sync::Arc;
        use lyra_core::{Catalog, Error, Result};

        struct ReadOnlyCatalog;
        impl Catalog for ReadOnlyCatalog {
            fn home(&self) -> Result<Vec<lyra_core::Shelf>> { Ok(Vec::new()) }
            fn search(&self, _: &str) -> Result<lyra_core::SearchResults> { Ok(Default::default()) }
            fn suggestions(&self, _: &str) -> Result<Vec<String>> { Ok(Vec::new()) }
            fn browse(&self) -> Result<lyra_core::BrowseHome> { Err(Error::NotFound) }
            fn album(&self, _: &str) -> Result<lyra_core::Album> { Err(Error::NotFound) }
            fn playlist(&self, _: &str) -> Result<Playlist> { Err(Error::NotFound) }
            fn artist(&self, _: &str) -> Result<lyra_core::Artist> { Err(Error::NotFound) }
            fn lyrics(&self, _: &str) -> Result<lyra_core::Lyrics> { Err(Error::NotFound) }
            fn library_playlists(&self) -> Result<Vec<Playlist>> { Ok(Vec::new()) }
            fn library_albums(&self) -> Result<Vec<lyra_core::Album>> { Ok(Vec::new()) }
            fn library_songs(&self, _: usize) -> Result<Vec<Track>> { Ok(Vec::new()) }
            fn recently_played(&self) -> Result<Vec<lyra_core::Item>> { Ok(Vec::new()) }
            fn recently_added(&self) -> Result<Vec<lyra_core::Item>> { Ok(Vec::new()) }
            fn add_to_library(&self, _: lyra_core::LibraryAdd, _: &str) -> Result<()> { Err(Error::Other("nope".into())) }
            fn library_artists(&self) -> Result<Vec<lyra_core::Artist>> { Ok(Vec::new()) }
            fn library_artist(&self, _: &str) -> Result<lyra_core::Artist> { Err(Error::NotFound) }
            fn made_for_you(&self) -> Result<Vec<Playlist>> { Ok(Vec::new()) }
            fn image(&self, _: &str) -> Result<Vec<u8>> { Err(Error::NotFound) }
            fn radio(&self) -> Result<lyra_core::RadioHome> { Err(Error::NotFound) }
            fn station(&self, _: &str) -> Result<lyra_core::Station> { Err(Error::NotFound) }
            fn station_tracks(&self, _: &str, _: usize) -> Result<lyra_core::StationTracks> { Err(Error::NotFound) }
            fn can_edit_playlists(&self) -> bool { false }
        }

        let mut be = Backend::mock();
        be.catalog = Arc::new(ReadOnlyCatalog);
        let mut lyra = Lyra::new(be, Saved::default());
        lyra.lib_playlists = Load::Ready(vec![playlist("p.1", "Road Trip", false, None)]);
        lyra.open_add_playlist("anchor".into(), vec![]);
        // Read-only catalogs refuse to open the Add to Playlist popover altogether.
        assert!(lyra.add_playlist.is_none());

        // Even if forced open directly, New Playlist… and existing playlists stay disabled with an explanation.
        lyra.add_playlist = Some(AddPlaylistMenu {
            anchor: "anchor".into(),
            tracks: vec![],
        });

        let mut rt = rune::Runtime::new(lyra, crate::ui::view, (1060.0, 900.0), rune::Env::default());
        rt.frame(0.1);
        assert!(rt.find("add-pl-unavailable-note").is_some());
        let new_item = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("add-pl-new"))
            .expect("add-pl-new");
        assert!(new_item.disabled);
        let p1 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("add-pl-p.1"))
            .expect("add-pl-p.1");
        assert!(p1.disabled);
    }
}
