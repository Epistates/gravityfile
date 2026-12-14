//! The Miller preview pane: choosing what to preview and loading it off
//! the UI thread.

use std::path::PathBuf;

use tokio::sync::oneshot;

use super::state::LayoutMode;
use super::{App, PreviewLoad, PreviewRequest};
use crate::preview::{ImageContext, PreviewContent, PreviewLoader};

impl App {
    /// Scroll the file preview by `delta` rows.
    pub(super) fn scroll_preview(&mut self, delta: isize) {
        // `preview_area` is the pane inside its border, less the header line.
        let inner_height = usize::from(self.preview_area.get().height) + 1;
        let visible = self.preview_state.visible_rows(inner_height);
        self.preview_state.scroll_by(delta, visible);
    }

    /// Update the file preview for the currently selected item in Miller mode.
    pub(super) fn update_preview(&mut self) {
        // Only update preview in Miller mode for non-directory items. A
        // snapshot's paths belong to another machine, or another time, so the
        // file at one is not the file that was scanned.
        if self.layout_mode != LayoutMode::Miller || self.snapshot.is_some() {
            self.clear_preview();
            return;
        }

        let Some((view_node, _)) = self.get_view_root_node() else {
            self.clear_preview();
            return;
        };

        let Some(selected_child) = view_node.children.get(self.nav.miller_state.selected) else {
            self.clear_preview();
            return;
        };

        // Only show file preview for non-directories
        if selected_child.is_dir() {
            // For directories, we show child list directly via miller columns
            self.clear_preview();
            return;
        }

        // Get the full path to the selected file
        let file_path = self.nav.view_root.join(selected_child.file_name());

        self.schedule_preview(file_path, false);
    }

    pub(super) fn schedule_preview(&mut self, path: PathBuf, force: bool) {
        if !self.preview_state.begin_update(&path, force) {
            return;
        }
        self.request_preview(path);
    }

    /// Load the preview again, without clearing what is shown, when an image
    /// was encoded for a pane of another size: after a resize, or when the
    /// details panel or layout changed the pane's width.
    pub(super) fn refit_image_preview(&mut self) {
        let area = self.preview_area.get().as_size();
        if self.layout_mode != LayoutMode::Miller || !self.preview_state.image_needs_refit(area) {
            return;
        }
        let Some(path) = self.preview_state.path.clone() else {
            return;
        };
        self.preview_state.loading = true;
        self.request_preview(path);
    }

    fn request_preview(&mut self, path: PathBuf) {
        let mode = self.preview_state.mode;
        // Decoding and protocol encoding run in the background task with the
        // rest of the preview work, never inside `terminal.draw`.
        let image_context = self.image_picker.as_ref().map(|picker| ImageContext {
            picker: picker.clone(),
            area: self.preview_area.get().as_size(),
        });
        let request = PreviewRequest {
            path,
            mode,
            image_context,
        };
        if self.preview_rx.is_some() {
            self.pending_preview = Some(request);
        } else {
            self.start_preview(request);
        }
    }

    pub(super) fn start_preview(&mut self, request: PreviewRequest) {
        let PreviewRequest {
            path,
            mode,
            image_context,
        } = request;
        let (tx, rx) = oneshot::channel();
        self.preview_rx = Some(rx);
        tokio::task::spawn_blocking(move || {
            let result = PreviewLoader::load_with_mode(&path, mode, image_context.as_ref());
            let _ = tx.send(PreviewLoad { path, mode, result });
        });
    }

    pub(super) fn finish_preview(&mut self, preview: Option<PreviewLoad>) {
        self.preview_rx = None;
        if let Some(request) = self.pending_preview.take() {
            // A newer request supersedes this result even when path/mode match
            // (forced reload, or leaving and returning to the same selection).
            self.start_preview(request);
        } else if let Some(preview) = preview {
            self.preview_state
                .complete_update(&preview.path, preview.mode, preview.result);
        } else if self.preview_state.loading {
            self.preview_state.loading = false;
            self.preview_state.content =
                PreviewContent::Error("Preview worker ended without a result".into());
        }
    }

    pub(super) fn clear_preview(&mut self) {
        // Keep observing the active load so switching views cannot spawn a
        // second worker while the first is still reading or decoding.
        self.pending_preview = None;
        self.preview_state.clear();
    }
}

#[cfg(test)]
mod tests {
    use ratatui_image::picker::Picker;

    use super::super::harness::Harness;
    use crate::preview::PreviewContent;

    fn encoded_area(harness: &Harness) -> Option<ratatui::layout::Size> {
        match &harness.app.preview_state.content {
            PreviewContent::Image { area, .. } => Some(*area),
            _ => None,
        }
    }

    #[tokio::test]
    async fn an_image_is_encoded_again_when_the_preview_pane_changes_size() {
        let mut harness = Harness::scanned_sized(120, 40).await;
        let picture = harness.path("pic.png");
        image::RgbaImage::from_pixel(64, 64, image::Rgba([200, 30, 30, 255]))
            .save(&picture)
            .unwrap();
        harness.app.image_picker = Some(Picker::halfblocks());
        harness.press("R").await;
        harness.press("v").await;
        harness.select("pic.png").await;
        harness.settle().await;
        let first = encoded_area(&harness).expect("the image preview loaded");
        assert_eq!(first, harness.app.preview_area.get().as_size());

        // A smaller terminal: the old encode no longer fits the pane.
        harness.terminal.backend_mut().resize(70, 24);
        harness.draw();
        harness.settle().await;
        let shrunk = encoded_area(&harness).expect("still an image after the resize");
        assert_ne!(shrunk, first);
        assert_eq!(shrunk, harness.app.preview_area.get().as_size());

        // Opening the details panel narrows the pane again.
        harness.app.show_details = !harness.app.show_details;
        harness.draw();
        harness.settle().await;
        assert_eq!(
            encoded_area(&harness),
            Some(harness.app.preview_area.get().as_size())
        );
    }

    #[tokio::test]
    async fn a_snapshot_never_previews_files_from_the_local_filesystem() {
        let mut harness = Harness::snapshot().await;
        harness.press("v").await;
        harness.select("copy-a.bin").await;
        harness.settle().await;
        assert!(harness.app.preview_state.path.is_none());
        assert!(matches!(
            harness.app.preview_state.content,
            PreviewContent::Empty
        ));
    }
}
