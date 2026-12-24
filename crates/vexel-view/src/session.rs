//! The image on screen with its edits: undo steps and what of it is on disk.

use std::sync::Arc;

use crate::loader::{DecodedImage, FileStamp};

const MAX_UNDO_STEPS: usize = 16;
const MAX_UNDO_BYTES: usize = 256 * 1024 * 1024;

#[derive(Default)]
pub struct EditSession {
    /// Shared with the prefetch cache and the undo steps: switching images or pushing an
    /// undo step never copies the (potentially hundreds of MB) pixels.
    pub current: Option<Arc<DecodedImage>>,
    undo: Vec<Arc<DecodedImage>>,
    /// Pixels the file on disk holds.
    saved: Option<Arc<Vec<u8>>>,
}

impl EditSession {
    /// Starts over with an image as it is on disk (or none).
    pub fn show(&mut self, img: Option<Arc<DecodedImage>>) {
        self.saved = img.as_ref().map(|i| Arc::clone(&i.rgba));
        self.current = img;
        self.undo.clear();
    }

    /// Drops undo steps and unsaved state while the picture stays on screen, until the next
    /// one is decoded.
    pub fn leave(&mut self) {
        let current = self.current.take();
        self.show(current);
    }

    pub fn modified(&self) -> bool {
        match (&self.current, &self.saved) {
            (Some(img), Some(saved)) => !Arc::ptr_eq(&img.rgba, saved),
            _ => false,
        }
    }

    /// Runs `change` on the image and keeps the state before it for undo. Nothing happens
    /// if there is no image or `change` returns `false`.
    pub fn edit(&mut self, change: impl FnOnce(&mut DecodedImage) -> bool) -> bool {
        let Some(before) = self.current.clone() else {
            return false;
        };
        let mut img = DecodedImage::clone(&before);
        if !change(&mut img) {
            return false;
        }
        self.current = Some(Arc::new(img));
        self.undo.push(before);
        let mut total: usize = self.undo.iter().map(|i| i.rgba.len()).sum();
        while self.undo.len() > 1 && (self.undo.len() > MAX_UNDO_STEPS || total > MAX_UNDO_BYTES) {
            total -= self.undo.remove(0).rgba.len();
        }
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(mut prev) = self.undo.pop() else {
            return false;
        };
        if let Some(cur) = &self.current {
            // Undo does not change the file.
            Arc::make_mut(&mut prev).file = cur.file;
        }
        self.current = Some(prev);
        true
    }

    /// The file now holds the pixels of `written`, which may be older than the current ones.
    pub fn mark_saved(&mut self, written: &DecodedImage, file: FileStamp) {
        self.saved = Some(Arc::clone(&written.rgba));
        if let Some(img) = &mut self.current {
            Arc::make_mut(img).file = file;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::test_image;

    fn image(bytes: usize) -> Arc<DecodedImage> {
        Arc::new(test_image("a.png", (bytes / 4) as u32, 1, vec![0; bytes]))
    }

    fn rotate(s: &mut EditSession) {
        assert!(s.edit(|img| {
            img.rotate_90_cw();
            true
        }));
    }

    #[test]
    fn modified_compares_with_what_is_on_disk() {
        let mut s = EditSession::default();
        assert!(!s.modified());
        s.show(Some(image(8)));
        assert!(!s.modified());
        rotate(&mut s);
        assert!(s.modified());
        let written = s.current.clone().unwrap();
        let file = image(400).file;
        s.mark_saved(&written, file);
        assert!(!s.modified());

        // Back to the picture before the rotation; the file still has the rotated one.
        assert!(s.undo());
        assert!(s.modified());
        assert_eq!(s.current.as_ref().unwrap().file, file);
        assert_eq!(s.current.as_ref().unwrap().width, 2);
        assert!(!s.undo());

        s.show(Some(image(8)));
        rotate(&mut s);
        assert!(s.undo());
        assert!(!s.modified(), "undone up to the state on disk");
    }

    #[test]
    fn stays_modified_when_the_oldest_steps_are_gone() {
        let mut s = EditSession::default();
        s.show(Some(image(8)));
        for _ in 0..MAX_UNDO_STEPS + 3 {
            rotate(&mut s);
        }
        while s.undo() {}
        assert!(s.modified());
    }

    #[test]
    fn leaving_an_image_ends_its_edits() {
        let mut s = EditSession::default();
        s.show(Some(image(8)));
        rotate(&mut s);
        s.leave();
        assert!(!s.modified());
        assert!(!s.undo());
        assert!(s.current.is_some(), "still on screen while the next loads");
    }

    #[test]
    fn edits_made_while_saving_stay_unsaved() {
        let mut s = EditSession::default();
        s.show(Some(image(8)));
        rotate(&mut s);
        let written = s.current.clone().unwrap();
        rotate(&mut s);
        s.mark_saved(&written, written.file);
        assert!(s.modified());
        assert!(s.undo());
        assert!(!s.modified());
    }

    #[test]
    fn refused_edit_leaves_no_undo_step() {
        let mut s = EditSession::default();
        s.show(Some(image(8)));
        assert!(!s.edit(|img| img.crop(0, 0, 0, 0)));
        assert!(!s.modified());
        assert!(!s.undo());
    }
}
