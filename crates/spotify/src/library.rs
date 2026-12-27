//! The user's playlists and Liked Songs. They can have thousands of entries, so they are loaded
//! once and then only brought up to date.

use crate::web_api::{Library, LibraryPage, PAGE_SIZE, Row, RowAction, WebApi};
use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct LibraryList {
    pub rows: Arc<Vec<Row>>,
    /// What Spotify counts, which includes songs that are no longer available.
    pub total: usize,
}

impl LibraryList {
    /// Brings the list up to date from its first page alone, if songs were only added since.
    fn with_new_rows(&self, page: &LibraryPage) -> Option<Self> {
        // A list of one full page may have been cut off there.
        if page.is_full && self.total <= PAGE_SIZE {
            return None;
        }
        let added = page.total.checked_sub(self.total)?;
        let known = page.rows.get(added..)?;
        // Without a row that is in both, there is no telling where the old ones start.
        if known.is_empty() && !self.rows.is_empty() {
            return None;
        }
        if self.rows.get(..known.len())? != known {
            return None;
        }
        let new_rows = page.rows.iter().take(added);
        Some(Self {
            rows: Arc::new(new_rows.chain(self.rows.iter()).cloned().collect()),
            total: page.total,
        })
    }

    pub fn remove_song(&mut self, uri: &str) {
        let count = self.rows.len();
        Arc::make_mut(&mut self.rows)
            .retain(|row| !matches!(&row.action, RowAction::PlaySong(song) if song == uri));
        self.total = self.total.saturating_sub(count - self.rows.len());
    }
}

/// Loads a whole list. Sends what it has after each page, because long lists take a while.
pub(crate) async fn load(
    api: &WebApi,
    library: &Library,
    known: Option<LibraryList>,
    progress: UnboundedSender<LibraryList>,
) -> Result<LibraryList> {
    let mut rows = Vec::new();
    let mut offset = 0;
    loop {
        let mut page = api.library_page(library, offset).await?;
        // The covers of playlists have addresses that end within a day, so those are always
        // loaded again.
        if offset == 0
            && *library == Library::LikedSongs
            && let Some(updated) = known.as_ref().and_then(|known| known.with_new_rows(&page))
        {
            return Ok(updated);
        }
        rows.append(&mut page.rows);
        offset += PAGE_SIZE;
        let list = LibraryList {
            rows: Arc::new(rows.clone()),
            total: page.total.max(rows.len()),
        };
        // Neither the total nor the address of the next page is trusted while the pages are full.
        if !page.is_full && (page.is_last || offset >= page.total) {
            return Ok(list);
        }
        if progress.unbounded_send(list).is_err() {
            anyhow::bail!("nothing waits for this list anymore");
        }
    }
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedLibrary {
    pub playlists: Option<LibraryList>,
    pub liked_songs: Option<LibraryList>,
}

impl SavedLibrary {
    fn path() -> PathBuf {
        paths::data_dir().join("spotify_library.json")
    }

    pub fn read() -> Result<Self> {
        match std::fs::read(Self::path()) {
            Ok(library) => {
                serde_json::from_slice(&library).context("the saved Spotify lists are damaged")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("reading the saved Spotify lists"),
        }
    }

    pub fn write(&self) -> Result<()> {
        let path = Self::path();
        // Renamed into place, so that quitting in between doesn't leave half a file.
        let partial = path.with_extension("json.partial");
        std::fs::write(&partial, serde_json::to_vec(self)?)
            .and_then(|()| std::fs::rename(&partial, &path))
            .context("saving the Spotify lists")
    }

    pub fn delete() -> Result<()> {
        match std::fs::remove_file(Self::path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).context("deleting the saved Spotify lists")
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(name: &str) -> Row {
        Row {
            title: name.to_string().into(),
            detail: "Artist".into(),
            cover_url: None,
            action: RowAction::PlaySong(format!("spotify:track:{name}").into()),
        }
    }

    fn list(names: &[&str], total: usize) -> LibraryList {
        LibraryList {
            rows: Arc::new(names.iter().map(|name| song(name)).collect()),
            total,
        }
    }

    fn page(names: &[&str], total: usize) -> LibraryPage {
        LibraryPage {
            rows: names.iter().map(|name| song(name)).collect(),
            total,
            is_full: false,
            is_last: false,
        }
    }

    #[test]
    fn test_new_songs_are_added_without_loading_everything() {
        // One of the five songs is no longer available.
        let known = list(&["a", "b", "c", "d"], 5);
        assert_eq!(
            known.with_new_rows(&page(&["a", "b"], 5)),
            Some(known.clone())
        );
        assert_eq!(
            known.with_new_rows(&page(&["new", "a"], 6)),
            Some(list(&["new", "a", "b", "c", "d"], 6))
        );
    }

    #[test]
    fn test_other_changes_load_everything() {
        let known = list(&["a", "b", "c", "d"], 4);
        for page in [
            page(&["b", "c"], 3),
            page(&["a", "c"], 4),
            page(&["x", "y"], 6),
            page(&["x", "y"], 7),
        ] {
            assert_eq!(known.with_new_rows(&page), None);
        }
    }

    #[test]
    fn test_a_list_that_was_cut_off_is_loaded_again() {
        let names = (0..PAGE_SIZE).map(|ix| ix.to_string()).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let mut full_page = page(&names, PAGE_SIZE);
        full_page.is_full = true;
        let known = list(&names, PAGE_SIZE);
        assert_eq!(known.with_new_rows(&full_page), None);
    }

    #[test]
    fn test_removes_a_song() {
        let mut known = list(&["a", "b"], 3);
        known.remove_song("spotify:track:a");
        assert_eq!(known, list(&["b"], 2));
        known.remove_song("spotify:track:missing");
        assert_eq!(known, list(&["b"], 2));
    }

    #[test]
    fn test_saved_library_can_be_read_again() {
        let saved = SavedLibrary {
            playlists: None,
            liked_songs: Some(list(&["a"], 1)),
        };
        let json = serde_json::to_vec(&saved).expect("the lists should serialize");
        let read: SavedLibrary = serde_json::from_slice(&json).expect("the lists should be read");
        assert_eq!(read, saved);
    }
}
