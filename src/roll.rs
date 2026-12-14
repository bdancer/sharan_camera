//! What was taken, opened from the small picture: the Gallery's viewer, over the camera.
use crate::log;
use library::index::{Index, Item};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use ui::sys::now;
use ui::{Canvas, Rect, Touch};
use viewer::shelf::Shelf;
use viewer::viewer::Viewer;

/// Where photos and videos lie, and where the Gallery keeps what it knows about them.
#[derive(Clone)]
pub struct Places {
    pub folders: Vec<PathBuf>,
    pub albums: PathBuf,
    pub cache: PathBuf,
}
type List = Vec<Arc<Item>>;

pub struct Roll {
    shelf: Shelf,
    list: List,
    /// The list that the next viewer waits for.
    coming: Option<Receiver<List>>,
    viewer: Option<Viewer>,
    pub since: i64,
}
impl Places {
    /// Looks through the folders on a thread of its own; the second time only new files are read.
    pub fn list(&self) -> Receiver<List> {
        let (tell, list) = channel();
        let (folders, cache) = (self.folders.clone(), self.cache.clone());
        let body = move || {
            if let Err(e) = std::fs::create_dir_all(&cache) {
                log(&format!("{}: {e}", cache.display())); // then every file is read again the next time
            }
            let mut index = Index::open(folders, cache.join("camera-index"));
            index.scan();
            let _ = tell.send(index.items().to_vec()); // nobody may be waiting
            ui::wake();
        };
        let _ = std::thread::Builder::new().name("list".into()).spawn(body); // without it the viewer does not open
        list
    }
}
impl Roll {
    pub fn new(places: &Places) -> Roll {
        if let Some(Err(e)) = places.albums.parent().map(std::fs::create_dir_all) {
            log(&format!("{}: {e}", places.albums.display())); // favorites say it themselves when they are used
        }
        let shelf = Shelf::new(places.albums.clone(), places.cache.join("thumbs"), (1032, 2272));
        Roll { shelf, list: vec![], coming: None, viewer: None, since: 0 }
    }
    pub fn open(&mut self, places: &Places) {
        if self.viewer.is_none() && self.coming.is_none() {
            self.shelf.reload(); // the Gallery may have changed favorites meanwhile
            self.coming = Some(places.list());
        }
    }
    /// First thing in every frame. `true`: there is nothing to look at.
    pub fn begin(&mut self) -> bool {
        self.shelf.begin();
        let Some(list) = self.coming.as_ref().and_then(|c| c.try_recv().ok()) else { return false };
        (self.coming, self.list) = (None, self.shelf.visible(&list));
        if !self.list.is_empty() {
            (self.viewer, self.since) = (Some(Viewer::open(self.list.clone(), Path::new(""))), now());
            // the newest
            log(&format!("viewer: {} photos", self.list.len()));
        }
        self.list.is_empty()
    }
    pub fn viewing(&self) -> bool {
        self.viewer.is_some()
    }
    /// Nothing of the camera can be seen.
    /// A photo is being looked at, or is about to be.
    pub fn looking(&self) -> bool {
        self.viewer.is_some() || self.coming.is_some()
    }
    pub fn covers(&self) -> bool {
        self.viewer.as_ref().is_some_and(Viewer::covers)
    }
    /// After the camera has drawn. `true`: something moves.
    pub fn draw(&mut self, c: &mut Canvas, home: (Rect, f32)) -> bool {
        let moving = self.viewer.as_mut().is_some_and(|v| v.draw(c, &mut self.shelf, Some(home)));
        self.shelf.draw(c) || moving
    }
    /// The viewer has gone back into the small picture: the photo that is the newest now.
    pub fn left(&mut self) -> Option<Option<PathBuf>> {
        self.viewer.take_if(|v| v.closed())?;
        log("viewer closed");
        Some(self.shelf.visible(&self.list).first().map(|i| i.path.clone()))
    }
    /// `true`: the touch was not for the camera.
    pub fn touch(&mut self, t: &Touch) -> bool {
        if self.shelf.touch(t) {
            return true;
        }
        if let Some(v) = &mut self.viewer {
            v.touch(t, &mut self.shelf);
        }
        self.viewer.is_some()
    }
    pub fn pause(&mut self) {
        self.viewer.iter_mut().for_each(Viewer::pause);
    }
}
