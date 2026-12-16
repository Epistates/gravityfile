//! End-to-end journeys: key presses and clicks on a real scanned directory,
//! asserting on what a person would see and on the filesystem.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::harness::Harness;
use super::state::{LayoutMode, SortMode};
use super::{AppMode, UserSettings};

// --- Deleting -----------------------------------------------------------

#[tokio::test]
async fn deleting_a_selected_file_removes_it_from_disk_and_view() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-b.bin").await;
    harness.press("d").await;
    assert_eq!(harness.app.mode, AppMode::ConfirmDelete);
    harness.press("y").await;
    assert!(!harness.path("copy-b.bin").exists());
    assert!(!harness.tree_shows("copy-b.bin"), "{}", harness.screen());
    assert!(harness.screen().contains("copy-a.bin"));
}

#[tokio::test]
async fn rebound_keys_take_effect_and_the_delete_dialog_keeps_its_own() {
    let mut harness = Harness::scanned().await;
    let file: crate::keymap::KeymapFile = toml::from_str(
        r#"
        [[keymap]]
        on = "<C-n>"
        run = "move_down"

        [[keymap]]
        on = "y"
        run = "none"

        [[keymap]]
        on = "X"
        run = "delete"
        "#,
    )
    .unwrap();
    assert!(harness.app.keymap.apply(&file).is_empty());
    harness.select("copy-a.bin").await;
    harness.press("<c-n>").await;
    assert_eq!(harness.selected(), Some(harness.path("copy-b.bin")));
    // With y unbound, copying has no key, so the status bar stops offering
    // it (copying the path keeps its own key).
    let screen = harness.screen();
    let status = screen.lines().last().unwrap().replace("copy path", "");
    assert!(
        !status.contains("copy") && status.contains(" cut"),
        "{screen}"
    );
    // y is unbound in the explorer but still confirms a delete.
    harness.press("Xy").await;
    assert!(!harness.path("copy-b.bin").exists());
}

#[tokio::test]
async fn the_preview_scrolls_with_keys_and_the_wheel() {
    let mut harness = Harness::scanned_sized(120, 30).await;
    let text: String = (1..=200).map(|n| format!("line {n:03}\n")).collect();
    std::fs::write(harness.path("long.txt"), text).unwrap();
    harness.press("R").await;
    harness.press("v").await;
    harness.select("long.txt").await;
    assert!(
        harness.screen().contains("line 001"),
        "{}",
        harness.screen()
    );

    harness.press("JJ").await;
    let screen = harness.screen();
    assert!(
        !screen.contains("line 010") && screen.contains("line 011"),
        "{screen}"
    );
    harness.press("K").await;
    assert!(
        harness.screen().contains("line 006"),
        "{}",
        harness.screen()
    );

    // The wheel over the preview scrolls it rather than the selection.
    harness.scroll_down(110, 15).await;
    assert!(
        harness.screen().contains("line 011"),
        "{}",
        harness.screen()
    );
    assert_eq!(harness.selected(), Some(harness.path("long.txt")));

    // Scrolling stops at the end, and a new selection starts at the top.
    harness
        .press("JJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJJ")
        .await;
    assert!(
        harness.screen().contains("line 200"),
        "{}",
        harness.screen()
    );
    harness.press("kj").await;
    assert!(
        harness.screen().contains("line 001"),
        "{}",
        harness.screen()
    );
}

#[tokio::test]
async fn a_snapshot_is_browsed_read_only_without_touching_the_filesystem() {
    let mut harness = Harness::snapshot().await;
    let screen = harness.screen();
    assert!(screen.contains("snapshot home.json, read-only"), "{screen}");
    assert!(harness.tree_shows("copy-a.bin"), "{screen}");

    // Browsing works from the record, though none of these paths exist.
    harness.select("src").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
    assert!(harness.tree_shows("modified.rs"), "{}", harness.screen());
    harness.press("<bs><bs>").await;
    assert_eq!(harness.app.nav.view_root, harness.root(), "stays inside");
    assert!(harness.app.error.is_none(), "{:?}", harness.app.error);
    harness.press("b").await;
    assert!(harness.screen().contains(" apparent · "));

    // Nothing that would change files or rescan runs.
    let refused = |harness: &Harness| {
        harness
            .app
            .operation_message
            .as_ref()
            .is_some_and(|(ok, message)| !ok && message.contains("snapshot"))
    };
    harness.select("copy-a.bin").await;
    for keys in ["d", "r", "R", "a", "<c-z>"] {
        harness.app.operation_message = None;
        harness.press(keys).await;
        assert_eq!(harness.app.mode, AppMode::Normal, "{keys}");
        assert!(refused(&harness), "{keys}");
    }
    harness.app.operation_message = None;
    harness.press(":").await;
    harness.type_text("mkdir new").await;
    harness.press("<enter>").await;
    assert!(refused(&harness));

    // Duplicates need file contents; the view says so instead of searching.
    harness.press("<tab>").await;
    assert_eq!(harness.app.view, super::View::Duplicates);
    assert!(
        harness.screen().contains("compares file contents"),
        "{}",
        harness.screen()
    );
}

#[tokio::test]
async fn visual_mode_in_a_snapshot_cannot_delete_or_cut_files_that_exist_here() {
    let mut harness = Harness::snapshot_of_existing_files().await;
    harness.select("copy-a.bin").await;
    for keys in ["Vjd", "Vjx", "Vjd<enter>", "Vjdy"] {
        harness.app.operation_message = None;
        harness.press(keys).await;
        assert_eq!(harness.app.mode, AppMode::Normal, "{keys}");
        assert!(harness.app.marked.is_empty(), "{keys}");
        // A trailing y is the ordinary copy of the entry under the cursor.
        assert_ne!(
            harness.app.clipboard.mode,
            super::state::ClipboardMode::Cut,
            "{keys}"
        );
        assert!(harness.app.visual_state.is_none(), "{keys}");
        harness.app.clipboard.clear();
        harness.select("copy-a.bin").await;
    }
    assert!(harness.path("copy-a.bin").exists());
    assert!(harness.path("copy-b.bin").exists());

    // The deletion itself refuses too, whatever route led to it.
    harness.app.marked.insert(harness.path("copy-a.bin"));
    harness.app.mode = AppMode::ConfirmDelete;
    harness.press("y").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.path("copy-a.bin").exists());
    assert!(harness.app.marked.is_empty());
}

// --- Cancelling and quitting ---------------------------------------------

#[tokio::test]
async fn escape_cancels_a_running_deletion_and_leaves_the_files() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("d").await;
    assert_eq!(harness.app.mode, AppMode::ConfirmDelete);
    harness.press_unsettled("y").await;
    assert_eq!(harness.app.mode, AppMode::Deleting);
    harness.press_unsettled("<esc>").await;
    assert!(harness.app.op_token.is_cancelled());
    harness.settle().await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.path("copy-a.bin").exists());
    let (ok, message) = harness.app.deletion_message.clone().unwrap();
    assert!(!ok && message.contains("cancelled"), "{message}");
}

#[tokio::test]
async fn force_quit_exits_from_every_mode() {
    // Modes that read their keys directly, and prompts that take text.
    for keys in [
        "d", "V", "/", ":", "a", "r", "m", "?", "'", "B", ",", "<tab>d",
    ] {
        let mut harness = Harness::scanned().await;
        harness.select("copy-a.bin").await;
        harness.press(keys).await;
        harness.press("<c-c>").await;
        assert_eq!(harness.app.mode, AppMode::Quit, "{keys}");
    }
}

#[tokio::test]
async fn force_quit_during_a_deletion_cancels_it_and_exits_once_it_stops() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("d").await;
    harness.press_unsettled("y").await;
    assert_eq!(harness.app.mode, AppMode::Deleting);
    harness.press_unsettled("<c-c>").await;
    assert!(harness.app.op_token.is_cancelled());
    assert_ne!(harness.app.mode, AppMode::Quit, "waits for the worker");
    harness.settle().await;
    assert_eq!(harness.app.mode, AppMode::Quit);
    assert!(harness.path("copy-a.bin").exists());
}

#[tokio::test]
async fn a_second_force_quit_exits_without_waiting() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("d").await;
    harness.press_unsettled("y").await;
    harness.press_unsettled("<c-c>").await;
    assert_ne!(harness.app.mode, AppMode::Quit);
    harness.press_unsettled("<c-c>").await;
    assert_eq!(harness.app.mode, AppMode::Quit);
}

#[tokio::test]
async fn force_quit_while_an_entry_is_being_created_exits_when_it_finishes() {
    let mut harness = Harness::scanned().await;
    harness.press_unsettled("a").await;
    for character in "fresh.txt".chars() {
        harness.press_unsettled(&character.to_string()).await;
    }
    harness.press_unsettled("<enter>").await;
    assert_eq!(harness.app.mode, AppMode::UpdatingEntry);
    harness.press_unsettled("<esc>").await;
    assert_eq!(harness.app.mode, AppMode::UpdatingEntry, "esc only reports");
    harness.press_unsettled("<c-c>").await;
    assert_ne!(harness.app.mode, AppMode::Quit);
    harness.settle().await;
    assert_eq!(harness.app.mode, AppMode::Quit);
    assert!(harness.path("fresh.txt").exists());
}

#[tokio::test]
async fn q_leaves_visual_mode() {
    let mut harness = Harness::scanned().await;
    harness.press("Vjq").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.app.visual_state.is_none());
    assert!(harness.app.marked.is_empty());
}

// --- Prompts and lists ----------------------------------------------------

#[tokio::test]
async fn a_bookmark_on_d_is_jumped_to_not_deleted_from_the_bookmark_list() {
    let mut harness = Harness::scanned().await;
    let src = harness.path("src");
    harness.app.user_settings.bookmarks.set('d', src.clone());
    let before = harness.app.user_settings.bookmarks.marks.len();
    harness.press("B").await;
    assert_eq!(harness.app.mode, AppMode::BookmarkList);
    harness.press("d").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert_eq!(harness.app.nav.view_root, src);
    assert_eq!(harness.app.user_settings.bookmarks.marks.len(), before);

    // Delete still removes the highlighted bookmark.
    harness.press("B").await;
    assert_eq!(harness.app.mode, AppMode::BookmarkList);
    harness.press("<del>").await;
    assert_eq!(harness.app.user_settings.bookmarks.marks.len(), before - 1);
}

#[tokio::test]
async fn declining_a_delete_keeps_marks_when_d_marked_nothing_and_for_the_delete_command() {
    let mut harness = Harness::scanned().await;
    // `d` on the scan root marks nothing, so nothing is auto-marked.
    harness.app.nav.tree_state.selected = 0;
    harness.press("d").await;
    assert!(!harness.app.delete_auto_marked);

    // Marks made by hand, then :rm and a decline, are kept.
    harness.select("copy-a.bin").await;
    harness.press(" ").await;
    harness.press("j").await;
    harness.press(" ").await;
    assert_eq!(harness.app.marked.len(), 2);
    harness.press(":").await;
    harness.type_text("rm").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.mode, AppMode::ConfirmDelete);
    harness.press("n").await;
    assert_eq!(harness.app.marked.len(), 2);
}

#[tokio::test]
async fn settings_save_with_a_fixed_key_and_ask_before_discarding_edits() {
    let mut harness = Harness::scanned().await;
    let file: crate::keymap::KeymapFile = toml::from_str(
        r#"
        [[keymap]]
        on = "s"
        run = "none"
        "#,
    )
    .unwrap();
    assert!(harness.app.keymap.apply(&file).is_empty());

    // Saving does not depend on the sort binding.
    harness.app.settings_state = Some(super::state::SettingsState::new(
        harness.app.user_settings.clone(),
    ));
    harness.app.mode = AppMode::Settings;
    harness.press("s").await;
    assert_eq!(harness.app.mode, AppMode::Normal);

    // Closing with edits asks once, then discards.
    harness.app.settings_state = Some(super::state::SettingsState::new(
        harness.app.user_settings.clone(),
    ));
    harness.app.mode = AppMode::Settings;
    harness.press("<space>").await;
    assert!(harness.app.settings_state.as_ref().unwrap().dirty);
    harness.press("<esc>").await;
    assert_eq!(harness.app.mode, AppMode::Settings);
    let (_, message) = harness.app.operation_message.clone().unwrap();
    assert!(message.contains("Unsaved"), "{message}");
    harness.press("<esc>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
}

// --- Redraw coalescing ------------------------------------------------------

#[tokio::test]
async fn progress_reports_wait_for_the_tick_instead_of_forcing_a_redraw() {
    use super::{Background, ScanResult};
    let mut harness = Harness::scanned().await;
    for background in [
        Background::Scan(Some(ScanResult::Progress(
            gravityfile_scan::ScanProgress::new(),
        ))),
        Background::Operation(Some(ScanResult::DeletionProgress(
            super::state::DeletionProgress::new(3),
        ))),
        Background::Operation(Some(ScanResult::OperationProgress(
            gravityfile_ops::OperationProgress::new(gravityfile_ops::OperationType::Copy, 1, 1),
        ))),
    ] {
        harness.app.needs_redraw = false;
        harness.app.handle_background(background);
        assert!(!harness.app.needs_redraw);
    }
    assert!(harness.app.scan_progress.is_some());
    assert!(harness.app.deletion_progress.is_some());
    assert!(harness.app.operation_progress.is_some());

    // Anything else still draws at once.
    harness.app.needs_redraw = false;
    harness
        .app
        .handle_background(Background::Hooks(Some(Vec::new())));
    assert!(harness.app.needs_redraw);
}

#[test]
fn pointer_movement_and_key_releases_do_not_redraw() {
    use crossterm::event::{Event, KeyEventKind, MouseEvent, MouseEventKind};
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert!(!super::App::event_may_change_view(&mouse(
        MouseEventKind::Moved
    )));
    assert!(super::App::event_may_change_view(&mouse(
        MouseEventKind::ScrollDown
    )));
    let mut release = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    assert!(!super::App::event_may_change_view(&Event::Key(release)));
    assert!(super::App::event_may_change_view(&Event::Resize(80, 24)));
}

// --- The cursor stays on its entry ----------------------------------------------

#[tokio::test]
async fn a_finished_scan_keeps_the_cursor_on_its_entry_when_the_order_differs() {
    let mut harness = Harness::listed().await;
    harness.select("copy-b.bin").await;
    let mut tree = harness.scan_of_fixture();
    tree.root.children.reverse();
    harness
        .app
        .handle_scan_result(super::ScanResult::ScanComplete(Ok(Box::new(tree))));
    harness.settle().await;
    assert_eq!(harness.selected(), Some(harness.path("copy-b.bin")));
    harness.press("d").await;
    assert!(harness.app.marked.contains(&harness.path("copy-b.bin")));
    assert_eq!(harness.app.marked.len(), 1);
}

#[tokio::test]
async fn a_finished_scan_keeps_a_visual_selection_on_the_same_entries() {
    for miller in [false, true] {
        let mut harness = Harness::listed().await;
        if miller {
            harness.app.toggle_layout();
        }
        harness.select("copy-a.bin").await;
        harness.press("Vj").await;
        let first = harness.path("copy-a.bin");
        let second = harness.selected().unwrap();
        assert_ne!(first, second);
        let mut tree = harness.scan_of_fixture();
        tree.root.children.reverse();
        harness
            .app
            .handle_scan_result(super::ScanResult::ScanComplete(Ok(Box::new(tree))));
        harness.settle().await;
        harness.press("d").await;
        assert_eq!(harness.app.mode, AppMode::ConfirmDelete, "{miller}");
        let marked: std::collections::HashSet<_> = harness.app.marked.iter().cloned().collect();
        assert_eq!(marked, [first, second].into(), "{miller}");
    }
}

#[tokio::test]
async fn visual_selection_ends_when_its_start_is_removed() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("Vj").await;
    std::fs::remove_file(harness.path("copy-a.bin")).unwrap();
    harness.app.refresh_paths(vec![harness.path("copy-a.bin")]);
    harness.settle().await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.app.visual_state.is_none());
    assert!(harness.app.marked.is_empty());
}

#[tokio::test]
async fn renaming_moves_the_cursor_with_the_entry() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("r<c-u>").await;
    harness.type_text("zzz.bin").await;
    harness.press("<enter>").await;
    // Equal sizes sort by name, so the renamed entry moves below its twin.
    assert_eq!(harness.selected(), Some(harness.path("zzz.bin")));
    harness.press("d").await;
    assert!(harness.app.marked.contains(&harness.path("zzz.bin")));
}

#[tokio::test]
async fn creating_an_entry_does_not_move_the_cursor_off_its_entry() {
    for miller in [false, true] {
        let mut harness = Harness::scanned().await;
        if miller {
            harness.app.toggle_layout();
        }
        harness.select("empty").await;
        harness.press("a").await;
        harness.type_text("big").await;
        harness.press("<enter>").await;
        assert_eq!(harness.selected(), Some(harness.path("empty")), "{miller}");
    }
}

#[tokio::test]
async fn sorting_keeps_the_cursor_on_its_entry_and_updates_the_preview() {
    let mut harness = Harness::scanned().await;
    harness.app.toggle_layout();
    harness.select("copy-b.bin").await;
    for _ in 0..3 {
        harness.press("s").await;
        assert_eq!(harness.selected(), Some(harness.path("copy-b.bin")));
        assert_eq!(
            harness.app.preview_state.path,
            Some(harness.path("copy-b.bin")),
            "the preview follows the entry"
        );
    }
}

#[tokio::test]
async fn deleting_the_trailing_rows_leaves_the_cursor_in_range() {
    for miller in [false, true] {
        let mut harness = Harness::scanned().await;
        if miller {
            harness.app.toggle_layout();
        }
        harness.press("G").await;
        harness.press("Vkk").await;
        harness.press("dy").await;
        let selected = harness.selected();
        assert!(selected.is_some(), "{miller}: {}", harness.screen());
        let len = if miller {
            harness.app.cached_miller_len
        } else {
            harness.app.cached_tree_len
        };
        let index = if miller {
            harness.app.nav.miller_state.selected
        } else {
            harness.app.nav.tree_state.selected
        };
        assert!(index < len, "{miller}: {index} of {len}");
        assert!(harness.app.nav.treemap_state.selected < harness.app.cached_treemap_len.max(1));
        // The cursor still acts on an entry.
        harness.press("d").await;
        assert_eq!(harness.app.mode, AppMode::ConfirmDelete, "{miller}");
    }
}

#[tokio::test]
async fn a_shrunken_list_does_not_keep_a_scroll_position_past_its_end() {
    let mut harness = Harness::scanned().await;
    harness.app.nav.tree_state.offset = 40;
    harness.app.nav.miller_state.offset = 40;
    harness.app.apply_refresh(Vec::new());
    assert_eq!(harness.app.nav.tree_state.offset, 0);
    assert_eq!(harness.app.nav.miller_state.offset, 0);
}

#[tokio::test]
async fn a_failed_rescan_keeps_what_the_tree_showed() {
    let mut harness = Harness::scanned().await;
    let before = harness.app.tree.as_ref().unwrap().root.file_count();
    harness.app.apply_refresh(vec![super::state::Refreshed {
        path: harness.path("src"),
        entry: Err("transient failure".into()),
    }]);
    assert_eq!(harness.app.tree.as_ref().unwrap().root.file_count(), before);
    assert!(
        harness
            .app
            .tree
            .as_ref()
            .unwrap()
            .find(&harness.path("src"))
            .is_some()
    );
    assert!(
        harness
            .app
            .error
            .as_deref()
            .unwrap()
            .contains("transient failure")
    );
}

#[tokio::test]
async fn totals_and_order_stay_exact_across_changes_in_any_sort_order() {
    let mut harness = Harness::scanned().await;
    for round in 0..6 {
        harness.press("s").await;
        let name = format!("added-{round}.txt");
        std::fs::write(
            harness.path("src").join(&name),
            vec![b'x'; 100 * (round + 1)],
        )
        .unwrap();
        harness.app.refresh_paths(vec![harness.path("src")]);
        harness.settle().await;
        std::fs::remove_file(harness.path("copy-a.bin")).ok();
        harness.app.refresh_paths(vec![harness.path("copy-a.bin")]);
        harness.settle().await;
        let tree = harness.app.tree.as_ref().unwrap();
        let counted = gravityfile_core::TreeStats::collect(&tree.root, &tree.root_path);
        assert_eq!(
            format!("{:?}", tree.stats),
            format!("{counted:?}"),
            "{round}"
        );
        let mode = harness.app.sort_mode;
        for dir in [&tree.root, tree.find(&harness.path("src")).unwrap()] {
            assert!(
                dir.children
                    .windows(2)
                    .all(|pair| { super::App::compare_entries(mode, &pair[0], &pair[1]).is_le() }),
                "{round} {mode:?} not in order"
            );
        }
    }
}

// --- Analysis views ------------------------------------------------------

#[tokio::test]
async fn the_duplicates_view_is_analysed_again_after_a_delete() {
    let mut harness = Harness::scanned().await;
    harness.press("<tab>").await;
    assert_eq!(harness.app.view, super::View::Duplicates);
    assert!(harness.app.duplicates.is_some(), "{}", harness.screen());
    // Delete the marked duplicate from the view itself.
    harness.press("dy").await;
    assert!(!harness.path("copy-b.bin").exists() || !harness.path("copy-a.bin").exists());
    let screen = harness.screen();
    assert!(!screen.contains("not running"), "{screen}");
    assert!(harness.app.duplicates.is_some(), "{screen}");
    assert_eq!(harness.app.duplicates_state.selected_group, 0);
}

#[tokio::test]
async fn duplicate_selection_starts_over_for_another_directory() {
    let mut harness = Harness::scanned().await;
    harness.press("<tab>").await;
    harness.app.duplicates_state.selected_group = 3;
    harness.app.selected_stale_dir = 3;
    harness.app.go_to(harness.path("src"));
    assert_eq!(harness.app.duplicates_state.selected_group, 0);
    assert_eq!(harness.app.selected_stale_dir, 0);
}

#[tokio::test]
async fn age_view_selection_is_the_row_that_marking_marks() {
    let mut harness = Harness::scanned().await;
    harness.press("<tab><tab>").await;
    assert_eq!(harness.app.view, super::View::Age);
    harness.app.selected_stale_dir = 99;
    let seen = harness.app.get_selected_path();
    harness.press(" ").await;
    if let Some(seen) = seen {
        assert!(harness.app.marked.contains(&seen));
    } else {
        assert!(harness.app.marked.is_empty());
    }
}

// --- Clipboard and totals --------------------------------------------------

#[tokio::test]
async fn a_cancelled_move_leaves_its_items_cut_for_another_try() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("x").await;
    harness.select("src").await;
    harness.press_unsettled("p").await;
    assert_eq!(harness.app.mode, AppMode::Moving);
    assert!(harness.app.clipboard.is_empty(), "empty while it runs");
    harness.press_unsettled("<esc>").await;
    harness.settle().await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert_eq!(harness.app.clipboard.mode, super::state::ClipboardMode::Cut);
    assert_eq!(harness.app.clipboard.paths, [harness.path("copy-a.bin")]);
    assert!(harness.path("copy-a.bin").exists());

    // Pasting again completes the move and empties the clipboard.
    harness.press("p").await;
    assert!(harness.path("src/copy-a.bin").exists());
    assert!(!harness.path("copy-a.bin").exists());
    assert!(harness.app.clipboard.is_empty());
}

#[tokio::test]
async fn the_marked_total_counts_each_mark_once_wherever_it_is() {
    let mut harness = Harness::scanned().await;
    let size_of = |harness: &Harness, name: &str| {
        harness
            .app
            .tree
            .as_ref()
            .unwrap()
            .find(&harness.path(name))
            .unwrap()
            .size
    };
    let expected = ["copy-a.bin", "copy-b.bin", "src/modified.rs"]
        .iter()
        .map(|name| size_of(&harness, name))
        .sum::<u64>();
    assert!(expected > 0);
    harness.app.marked.insert(harness.path("copy-a.bin"));
    harness.app.marked.insert(harness.path("copy-b.bin"));
    harness.app.marked.insert(harness.path("src/modified.rs"));
    harness.app.marked.insert(harness.path("src/missing.rs"));
    assert_eq!(harness.app.marked_total_size(), expected);
}

#[tokio::test]
async fn opening_a_program_asks_first_and_moving_on_withdraws_the_question() {
    let mut harness = Harness::scanned().await;
    std::fs::write(harness.path("run.command"), "#!/bin/sh\n").unwrap();
    harness.press("R").await;
    harness.select("run.command").await;
    harness.press("<enter>").await;
    let (ok, message) = harness.app.operation_message.clone().unwrap();
    assert!(!ok && message.contains("run or installed"), "{message}");
    assert_eq!(harness.app.armed_open, Some(harness.path("run.command")));
    harness.press("j").await;
    assert!(harness.app.armed_open.is_none());
}

#[tokio::test]
async fn page_down_moves_by_a_screenful() {
    let mut harness = Harness::scanned_sized(100, 20).await;
    for n in 0..60 {
        std::fs::write(harness.path(&format!("file-{n:02}")), b"x").unwrap();
    }
    harness.press("R").await;
    let page = harness.app.viewport_height - 1;
    assert!(
        page > 5,
        "a 20-row terminal shows more than a handful of rows"
    );
    harness.press("<pgdn>").await;
    assert_eq!(harness.app.nav.tree_state.selected, page);
    harness.press("<pgdn><pgup>").await;
    assert_eq!(harness.app.nav.tree_state.selected, page);
}

#[tokio::test]
async fn the_whole_help_can_be_scrolled_into_view() {
    let mut harness = Harness::scanned_sized(70, 24).await;
    harness.press("?").await;
    assert!(
        harness.screen().contains("Move down"),
        "{}",
        harness.screen()
    );
    let (last_command, _) = crate::event::get_command_help().pop().unwrap();
    assert!(!harness.screen().contains(&last_command));
    harness.press("G").await;
    assert!(
        harness.screen().contains(&last_command),
        "{}",
        harness.screen()
    );
    harness.press("<esc>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
}

#[tokio::test]
async fn delete_never_targets_the_directory_being_viewed() {
    let mut harness = Harness::scanned().await;
    harness.press("g").await;
    assert_eq!(harness.selected().as_deref(), Some(harness.root()));
    harness.press("dy").await;
    assert!(harness.root().exists());
    assert!(harness.path("copy-a.bin").exists());
}

#[tokio::test]
async fn declining_a_delete_keeps_the_marks_you_made() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("<space>").await;
    harness.select("empty").await;
    harness.press("dn").await;
    assert!(harness.app.marked.contains(&harness.path("copy-a.bin")));
    assert!(!harness.app.marked.contains(&harness.path("empty")));
    assert!(harness.path("copy-a.bin").exists());
}

#[tokio::test]
async fn deleting_inside_a_subdirectory_keeps_the_whole_scan() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    harness.select("src").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
    harness.select("modified.rs").await;
    harness.press("dy").await;
    assert!(!harness.path("src/modified.rs").exists());

    // The scan still covers the root it started from, with real sizes.
    assert_eq!(harness.app.path, root);
    let tree = harness.app.tree.as_ref().expect("a tree");
    assert_eq!(tree.root_path, root);
    harness.press("<bs>").await;
    assert_eq!(harness.app.nav.view_root, root);
    let screen = harness.screen();
    let copy = screen
        .lines()
        .find(|line| line.contains("copy-a.bin"))
        .unwrap();
    assert!(
        copy.contains("kB"),
        "sizes are known after going back:\n{screen}"
    );
}

// --- Searching and sorting ----------------------------------------------

#[tokio::test]
async fn search_uses_smart_case() {
    let mut harness = Harness::scanned().await;
    std::fs::write(harness.path("README.md"), "read me").unwrap();
    harness.press("R").await;
    let mut search = async |query: &str| {
        harness.press("/").await;
        assert_eq!(harness.app.mode, AppMode::Search);
        harness.type_text(query).await;
        let names: Vec<String> = (harness.app.search_state.results.iter())
            .map(|result| result.display.clone())
            .collect();
        harness.press("<esc>").await;
        names
    };
    // Lowercase ignores case; a capital makes the query exact.
    assert!(
        search("readme")
            .await
            .iter()
            .any(|name| name == "README.md")
    );
    assert!(
        search("README")
            .await
            .iter()
            .any(|name| name == "README.md")
    );
    assert!(search("Readme").await.is_empty());
    assert!(search("COPY").await.is_empty());
}

#[tokio::test]
async fn search_facets_narrow_by_size_type_and_extension() {
    let mut harness = Harness::scanned().await;
    let mut search = async |query: &str| {
        harness.press("/").await;
        harness.type_text(query).await;
        let names: Vec<String> = (harness.app.search_state.results.iter())
            .map(|result| result.display.clone())
            .collect();
        harness.press("<esc>").await;
        names
    };
    // Facets alone list matches largest first; directories are excluded by type.
    let large = search("size>=8kb type:f").await;
    assert!(
        large.len() == 2 && large.iter().all(|name| name.starts_with("copy-")),
        "{large:?}"
    );
    // Facets combine with search text.
    assert_eq!(search("copy ext:bin size>1mb").await, Vec::<String>::new());
    let modified = format!("src{}modified.rs", std::path::MAIN_SEPARATOR);
    assert_eq!(search("ext:rs").await, [modified]);
    // A malformed facet is just text, which here matches nothing.
    assert!(search("size>lots").await.is_empty());
}

#[tokio::test]
async fn sort_order_survives_a_rescan() {
    let mut harness = Harness::scanned().await;
    while harness.app.sort_mode != SortMode::NameAscending {
        harness.press("s").await;
    }
    let order = |screen: &str| {
        ["a-very-long", "copy-a.bin", "empty", "src"].map(|name| {
            screen
                .find(name)
                .unwrap_or_else(|| panic!("{name}:\n{screen}"))
        })
    };
    let before = order(&harness.screen());
    assert!(before.is_sorted(), "{}", harness.screen());
    harness.press("R").await;
    assert!(order(&harness.screen()).is_sorted(), "{}", harness.screen());
}

// --- Navigating ---------------------------------------------------------

#[tokio::test]
async fn going_back_selects_the_directory_left_after_a_resort_and_layout_switch() {
    let mut harness = Harness::scanned().await;
    harness.select("src").await;
    harness.press("<enter>").await;
    // Inside src, re-sort by name and switch to Miller columns.
    while harness.app.sort_mode != SortMode::NameAscending {
        harness.press("s").await;
    }
    harness.press("v").await;
    assert_eq!(harness.app.layout_mode, LayoutMode::Miller);
    harness.press("<bs>").await;
    assert_eq!(harness.app.nav.view_root, harness.root());
    assert_eq!(harness.selected(), Some(harness.path("src")));
    // Entering again and coming back the other way round works too.
    harness.press("<enter>v<bs>").await;
    assert_eq!(harness.app.layout_mode, LayoutMode::Tree);
    assert_eq!(harness.selected(), Some(harness.path("src")));
}

#[tokio::test]
async fn backspace_goes_back_in_the_treemap() {
    let mut harness = Harness::scanned().await;
    harness.select("src").await;
    harness.press("<enter>").await;
    while harness.app.view != super::View::Treemap {
        harness.press("<tab>").await;
    }
    harness.press("<bs>").await;
    assert_eq!(harness.app.nav.view_root, harness.root());
}

#[tokio::test]
async fn going_to_an_ancestor_of_the_scan_root_lists_it() {
    // The fixture is a hidden `.tmp…` directory.
    let settings = UserSettings {
        show_hidden: true,
        scan_on_startup: false,
        ..UserSettings::default()
    };
    let mut harness = Harness::scanned_with(100, 30, settings).await;
    let parent = harness.root().parent().unwrap().to_path_buf();
    let name = harness
        .root()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // The prompt starts with the current path; Ctrl-U clears it.
    harness.press("<c-g><c-u>").await;
    harness.type_text(&parent.to_string_lossy()).await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, parent);
    // The parent is shared with other tests, so the row may be off-screen.
    let tree = harness.app.tree.as_ref().expect("a listing");
    assert_eq!(tree.root_path, parent);
    assert!(tree.root.children.iter().any(|child| child.name == name));
    // Going back returns to the scanned tree's directory.
    harness.press("<bs>").await;
    assert_eq!(harness.app.nav.view_root, harness.root());
}

#[tokio::test]
async fn each_tab_keeps_its_own_place_selection_and_history() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    // Tab 1: into src, selecting modified.rs.
    harness.select("src").await;
    harness.press("<enter>").await;
    harness.select("modified.rs").await;
    // Tab 2 opens on src too, then goes into nested.
    harness.press("<c-t>").await;
    harness.select("nested").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src/nested"));

    // Back on tab 1, the selection survived and Backspace follows tab 1's
    // own history, not tab 2's.
    harness.press("1").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
    assert_eq!(harness.selected(), Some(harness.path("src/modified.rs")));
    harness.press("<bs>").await;
    assert_eq!(harness.app.nav.view_root, root);

    // Tab 2 is still where it was left.
    harness.press("2").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src/nested"));
    harness.press("<bs>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
}

#[tokio::test]
async fn a_tab_whose_directory_was_deleted_elsewhere_moves_to_what_remains() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    harness.press("<c-t>").await;
    harness.select("src").await;
    harness.press("<enter>").await;
    harness.select("nested").await;
    harness.press("<enter>").await;
    // Tab 1 deletes src, and tab 2's directory with it.
    harness.press("1").await;
    harness.select("src").await;
    harness.press("dy").await;
    assert!(!harness.path("src").exists());
    harness.press("2").await;
    assert_eq!(harness.app.nav.view_root, root);
    assert!(harness.tree_shows("copy-a.bin"), "{}", harness.screen());
}

#[tokio::test]
async fn closing_a_tab_returns_to_the_other_tabs_directory() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    harness.press("<c-t>").await;
    assert_eq!(harness.app.tab_manager.len(), 2);
    harness.select("src").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
    harness.press("<c-w>").await;
    assert_eq!(harness.app.tab_manager.len(), 1);
    assert_eq!(harness.app.nav.view_root, root);
    assert!(
        harness.screen().contains("copy-a.bin"),
        "{}",
        harness.screen()
    );
}

/// A directory outside the fixture, with a file in it.
fn outside_dir(file: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = dunce::canonicalize(directory.path()).unwrap();
    std::fs::write(path.join(file), "contents").unwrap();
    (directory, path)
}

#[tokio::test]
async fn a_destination_outside_the_tree_is_listed_without_blocking_and_esc_cancels_it() {
    let mut harness = Harness::scanned().await;
    let (_outside, far) = outside_dir("far.txt");
    let before = std::sync::Arc::clone(harness.app.tree.as_ref().unwrap());
    let root = harness.root().to_path_buf();

    harness.app.go_to(far.clone());
    let screen = harness.draw();
    // Nothing has changed yet, and the screen says what is happening.
    assert!(harness.app.pending_reach.is_some());
    assert!(std::sync::Arc::ptr_eq(
        harness.app.tree.as_ref().unwrap(),
        &before
    ));
    assert_eq!(harness.app.nav.view_root, root);
    assert!(screen.contains("opening"), "{screen}");

    // Keys still work while it is pending.
    let first = harness.selected();
    harness.press_unsettled("j").await;
    assert_ne!(harness.selected(), first);

    harness.press_unsettled("<esc>").await;
    assert!(harness.app.pending_reach.is_none());
    assert!(harness.screen().contains("Cancelled opening"));

    // The listing that was already running arrives late and is ignored.
    harness.settle().await;
    assert!(std::sync::Arc::ptr_eq(
        harness.app.tree.as_ref().unwrap(),
        &before
    ));
    assert_eq!(harness.app.nav.view_root, root);
    assert!(harness.app.nav.back.is_empty());
}

#[tokio::test]
async fn a_newer_navigation_supersedes_an_older_one_still_listing() {
    let mut harness = Harness::scanned().await;
    let (_first, first) = outside_dir("first.txt");
    let (_second, second) = outside_dir("second.txt");
    harness.app.go_to(first);
    harness.app.go_to(second.clone());
    harness.settle().await;
    assert_eq!(harness.app.nav.view_root, second);
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, second);
    assert_eq!(harness.app.nav.back.len(), 1);
    assert_eq!(harness.app.nav.back[0].dir, harness.root());
    assert!(harness.screen().contains("second.txt"));

    // Moving to a directory already in the tree also replaces a pending one.
    let (_third, third) = outside_dir("third.txt");
    harness.app.go_to(third);
    harness.app.go_to_root();
    harness.settle().await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, second);
    assert!(harness.app.pending_reach.is_none());
}

#[tokio::test]
async fn a_typed_path_is_resolved_off_the_ui_thread() {
    let mut harness = Harness::scanned().await;
    let (_outside, far) = outside_dir("far.txt");
    harness.press("<c-g>").await;
    assert_eq!(harness.app.mode, AppMode::GoingTo);
    // The prompt is pre-filled with the current directory.
    let filled = harness.app.nav.view_root.to_string_lossy().len();
    harness.press(&"<bs>".repeat(filled)).await;
    harness.type_text(&far.to_string_lossy()).await;
    harness.press_unsettled("<enter>").await;
    assert!(
        harness.app.pending_reach.is_some(),
        "resolving happens in the background"
    );
    assert_eq!(harness.app.mode, AppMode::Normal);
    harness.settle().await;
    assert_eq!(harness.app.nav.view_root, far);
    assert!(harness.screen().contains("far.txt"));

    // A path that is not a directory reports it and goes nowhere.
    harness.press("<c-g>").await;
    let filled = harness.app.nav.view_root.to_string_lossy().len();
    harness.press(&"<bs>".repeat(filled)).await;
    harness
        .type_text(&far.join("far.txt").to_string_lossy())
        .await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, far);
    assert!(
        harness
            .app
            .error
            .as_ref()
            .unwrap()
            .contains("Not a directory")
    );
}

#[tokio::test]
async fn cancelling_a_tab_switch_to_an_unlisted_place_shows_the_scan_root() {
    let mut harness = Harness::scanned().await;
    let (_outside, far) = outside_dir("far.txt");
    // Tab 2 goes outside the scan, replacing the tree.
    harness.press("<c-t>").await;
    harness.app.go_to(far.clone());
    harness.settle().await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, far);

    // Tab 1 is back at the old root, which has to be listed again (a
    // finished scan kept for it would be shown at once).
    harness.app.scanned_cache.as_mut().unwrap().clear();
    harness.press_unsettled("1").await;
    assert!(harness.app.pending_reach.is_some());
    harness.press_unsettled("<esc>").await;
    assert!(harness.app.pending_reach.is_none());
    harness.settle().await;
    // It shows what the tree has, not a directory the tree lacks.
    assert_eq!(harness.app.nav.view_root, far);
    assert!(harness.app.get_view_root_node().is_some());
}

/// Deliver background results as the run loop does until `done` holds.
async fn deliver_until(harness: &mut Harness, done: impl Fn(&super::App) -> bool) {
    while !done(&harness.app) {
        let background = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            harness.app.next_background(),
        )
        .await
        .expect("a background task stopped making progress");
        harness.app.handle_background(background);
    }
    harness.draw();
}

/// A scan of the fixture root that the test finishes by hand, running on
/// tab 1 while tab 2 sits outside the scanned tree. Returns the sender that
/// completes it, its token, and the tab 2 directory.
async fn running_scan_with_a_tab_outside(
    harness: &mut Harness,
) -> (
    tokio::sync::mpsc::Sender<super::ScanResult>,
    tokio_util::sync::CancellationToken,
    tempfile::TempDir,
    std::path::PathBuf,
) {
    let (outside, far) = outside_dir("far.txt");
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    harness.app.scan_rx = Some(receiver);
    harness.app.scan_progress = Some(gravityfile_scan::ScanProgress::new());
    let token = harness.app.scan_token.clone();
    harness.press_unsettled("<c-t>").await;
    harness.app.nav.view_root = far.clone();
    harness.press_unsettled("1").await;
    assert_eq!(harness.app.nav.view_root, harness.root());
    (sender, token, outside, far)
}

#[tokio::test]
async fn switching_to_a_tab_outside_the_scan_keeps_the_other_tabs_scan_running() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    let finished = harness.scan_of_fixture();
    let (sender, token, _outside, far) = running_scan_with_a_tab_outside(&mut harness).await;

    harness.press_unsettled("2").await;
    deliver_until(&mut harness, |app| app.pending_reach.is_none()).await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, far);
    assert!(harness.screen().contains("far.txt"));
    // The scan is still running, for a tree that is not shown, so the
    // header does not claim this one is being scanned.
    assert!(!token.is_cancelled());
    assert_eq!(harness.app.parked_scans.len(), 1);
    assert_eq!(harness.app.parked_scans[0].root, root);
    assert!(harness.app.scan_progress.is_none());
    assert!(harness.app.scan_rx.is_none());
    assert!(!harness.screen().contains("scanning"));

    // When it finishes, its result is kept rather than replacing this tree.
    sender
        .send(super::ScanResult::ScanComplete(Ok(Box::new(finished))))
        .await
        .unwrap();
    deliver_until(&mut harness, |app| app.parked_scans.is_empty()).await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, far);
    assert!(harness.screen().contains("Scan of"), "{}", harness.screen());
    assert!(
        harness
            .app
            .scanned_cache
            .as_ref()
            .unwrap()
            .contains_key(&root)
    );

    // Going back to tab 1 shows that finished scan at once.
    harness.press_unsettled("1").await;
    assert!(harness.app.pending_reach.is_none());
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, root);
    assert!(harness.app.has_full_scan);
    assert!(harness.screen().contains("copy-a.bin"));
}

#[tokio::test]
async fn a_scan_that_finishes_in_the_background_is_recorded_in_the_history() {
    use gravityfile_core::history;
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    let place = tempfile::tempdir().unwrap();
    let file = place.path().join("history.jsonl");
    harness.app.history_file = Some(file.clone());
    let finished = harness.scan_of_fixture();
    // The record holds the root's size, directories' own blocks included.
    let expected = finished.total_size();
    let (sender, _token, _outside, far) = running_scan_with_a_tab_outside(&mut harness).await;
    harness.press_unsettled("2").await;
    deliver_until(&mut harness, |app| app.pending_reach.is_none()).await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, far);
    let shown = std::sync::Arc::clone(harness.app.tree.as_ref().unwrap());
    assert!(!file.exists());

    sender
        .send(super::ScanResult::ScanComplete(Ok(Box::new(finished))))
        .await
        .unwrap();
    deliver_until(&mut harness, |app| app.parked_scans.is_empty()).await;
    // The write runs on the blocking pool; wait for it to land.
    let mut records = Vec::new();
    for _ in 0..500 {
        records = history::read(&file, Some(&root)).unwrap_or_default();
        if !records.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(records.len(), 1, "recorded once, as the scan's own tree");
    assert_eq!(records[0].root, root);
    assert_eq!(records[0].size, expected);
    // The tree on show, and what is known about it, are untouched.
    assert!(std::sync::Arc::ptr_eq(
        harness.app.tree.as_ref().unwrap(),
        &shown
    ));
    assert!(harness.app.history_rx.is_none());
    assert!(harness.app.history_baseline.is_none());

    // Showing the finished scan again is not a second scan.
    harness.press_unsettled("1").await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, root);
    harness.settle().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(history::read(&file, Some(&root)).unwrap().len(), 1);
}

#[tokio::test]
async fn coming_back_to_a_tab_whose_scan_is_still_running_resumes_it() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    let finished = harness.scan_of_fixture();
    let (sender, token, _outside, far) = running_scan_with_a_tab_outside(&mut harness).await;
    harness.press_unsettled("2").await;
    deliver_until(&mut harness, |app| app.pending_reach.is_none()).await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, far);
    assert_eq!(harness.app.parked_scans.len(), 1);

    // No finished scan to show yet: tab 1's directory is listed again, and
    // the scan that never stopped is what the header shows.
    harness.app.scanned_cache.as_mut().unwrap().clear();
    harness.press_unsettled("1").await;
    deliver_until(&mut harness, |app| app.pending_reach.is_none()).await;
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, root);
    assert!(harness.app.parked_scans.is_empty());
    assert!(harness.app.scan_rx.is_some() && harness.app.scan_progress.is_some());
    assert!(!token.is_cancelled());
    assert!(
        harness.screen().contains("scanning"),
        "{}",
        harness.screen()
    );

    sender
        .send(super::ScanResult::ScanComplete(Ok(Box::new(finished))))
        .await
        .unwrap();
    deliver_until(&mut harness, |app| app.scan_rx.is_none()).await;
    assert!(harness.app.has_full_scan);
    assert!(harness.app.scan_progress.is_none());
    assert_eq!(harness.app.tree.as_ref().unwrap().root_path, root);
}

#[tokio::test]
async fn bookmarks_are_written_off_the_ui_thread_one_after_another() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let mut harness = Harness::scanned().await;
    let written: Arc<Mutex<Vec<(usize, std::thread::ThreadId)>>> = Arc::default();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let blocked = AtomicBool::new(false);
    let log = Arc::clone(&written);
    // The first write stalls, as on a slow disk, until the test lets it go.
    harness.app.settings_writer = Arc::new(move |settings: &UserSettings| {
        if !blocked.swap(true, Ordering::SeqCst) {
            gate.lock().unwrap().recv().unwrap();
        }
        log.lock()
            .unwrap()
            .push((settings.bookmarks.marks.len(), std::thread::current().id()));
        Ok(())
    });
    let base = harness.app.user_settings.bookmarks.marks.len();
    harness.app.set_bookmark('1');
    harness.app.set_bookmark('2');
    harness.app.set_bookmark('3');
    // The interface carries on while the disk is stalled.
    harness.press_unsettled("j").await;
    assert!(written.lock().unwrap().is_empty());

    release.send(()).unwrap();
    harness.settle().await;
    let written = written.lock().unwrap();
    // Every change reached the disk, in the order it was made, so the last
    // write is the newest and nothing was overwritten by an older one.
    let sizes: Vec<usize> = written.iter().map(|(size, _)| *size).collect();
    assert_eq!(sizes, [base + 1, base + 2, base + 3]);
    assert!(
        written
            .iter()
            .all(|(_, thread)| *thread != std::thread::current().id())
    );
    assert!(harness.app.error.is_none());
}

/// Open the settings modal with `scan_on_startup` flipped, as the user would
/// before pressing the save key. Returns the new value.
fn edit_scan_on_startup(harness: &mut Harness) -> bool {
    let edited = !harness.app.user_settings.scan_on_startup;
    let mut state = super::state::SettingsState::new(harness.app.user_settings.clone());
    state.settings.scan_on_startup = edited;
    state.dirty = true;
    harness.app.settings_state = Some(state);
    harness.app.mode = AppMode::Settings;
    edited
}

#[tokio::test]
async fn saving_settings_is_queued_with_bookmark_writes_so_the_latest_state_wins() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let mut harness = Harness::scanned().await;
    // (bookmarks, scan_on_startup, thread) of each write, in landing order.
    let written: Arc<Mutex<Vec<(usize, bool, std::thread::ThreadId)>>> = Arc::default();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let blocked = AtomicBool::new(false);
    let log = Arc::clone(&written);
    harness.app.settings_writer = Arc::new(move |settings: &UserSettings| {
        if !blocked.swap(true, Ordering::SeqCst) {
            gate.lock().unwrap().recv().unwrap();
        }
        log.lock().unwrap().push((
            settings.bookmarks.marks.len(),
            settings.scan_on_startup,
            std::thread::current().id(),
        ));
        Ok(())
    });
    let base = harness.app.user_settings.bookmarks.marks.len();
    let before = harness.app.user_settings.scan_on_startup;
    // A bookmark write is stalled on the disk when the settings are saved
    // and another bookmark is made.
    harness.app.set_bookmark('1');
    let edited = edit_scan_on_startup(&mut harness);
    harness.press_unsettled("s").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    harness.app.set_bookmark('2');
    assert!(
        written.lock().unwrap().is_empty(),
        "nothing is written on the UI thread"
    );

    release.send(()).unwrap();
    harness.settle().await;
    let written = written.lock().unwrap();
    let writes: Vec<(usize, bool)> = written.iter().map(|(n, on, _)| (*n, *on)).collect();
    // Each write holds the state when it was queued, in that order, and the
    // last holds everything: no older snapshot lands after a newer one.
    assert_eq!(
        writes,
        [(base + 1, before), (base + 1, edited), (base + 2, edited)]
    );
    assert!(
        written
            .iter()
            .all(|(_, _, thread)| *thread != std::thread::current().id())
    );
    assert!(harness.app.error.is_none());
    assert_eq!(harness.app.user_settings.scan_on_startup, edited);
}

#[tokio::test]
async fn a_failed_settings_write_is_reported() {
    let mut harness = Harness::scanned().await;
    harness.app.settings_writer =
        std::sync::Arc::new(|_| Err(std::io::Error::other("disk is full")));
    let edited = edit_scan_on_startup(&mut harness);
    harness.press("s").await;
    let error = harness.app.error.as_ref().expect("the failure is shown");
    assert!(
        error.contains("Failed to save settings: disk is full"),
        "{error}"
    );
    assert_eq!(harness.app.user_settings.scan_on_startup, edited);
}

#[tokio::test]
async fn a_failed_bookmark_write_is_reported() {
    let mut harness = Harness::scanned().await;
    harness.app.settings_writer =
        std::sync::Arc::new(|_| Err(std::io::Error::other("disk is full")));
    harness.app.set_bookmark('x');
    harness.settle().await;
    let error = harness.app.error.as_ref().expect("the failure is shown");
    assert!(
        error.contains("Failed to save bookmarks: disk is full"),
        "{error}"
    );
}

#[tokio::test]
async fn going_up_keeps_the_finished_scan_of_the_directory_just_left() {
    // Temporary directories are named with a leading dot.
    let settings = UserSettings {
        show_hidden: true,
        ..UserSettings::default()
    };
    let mut harness = Harness::scanned_with(100, 30, settings).await;
    let root = harness.root().to_path_buf();
    harness.press("<bs>").await;
    let parent = root.parent().unwrap().to_path_buf();
    let tree = harness.app.tree.as_ref().unwrap();
    assert_eq!(tree.root_path, parent);
    // The listing of the parent shows the directory left with its scanned
    // contents, merged in where the listing was made (off the UI thread).
    assert!(
        tree.find(&root.join("src/nested")).is_some(),
        "the scan of {} was not kept",
        root.display()
    );
}

#[tokio::test]
async fn the_saved_default_layout_is_used_at_startup() {
    let settings = UserSettings {
        default_layout: LayoutMode::Miller,
        ..UserSettings::default()
    };
    let harness = Harness::scanned_with(100, 30, settings).await;
    assert_eq!(harness.app.layout_mode, LayoutMode::Miller);
}

// --- Drawing and the mouse ----------------------------------------------

#[tokio::test]
async fn sizes_line_up_at_every_depth() {
    let harness = Harness::scanned().await;
    let screen = harness.screen();
    let column = |name: &str| {
        let line = screen.lines().find(|line| line.contains(name)).unwrap();
        line.chars().position(|c| c == 'k').expect("a size in kB")
    };
    assert_eq!(column("copy-a.bin"), column(" src"), "\n{screen}");
}

#[tokio::test]
async fn double_clicking_a_directory_enters_it() {
    let mut harness = Harness::scanned().await;
    let row = harness.row_of(" src");
    harness.click(10, row).await;
    harness.click(10, row).await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
}

#[tokio::test]
async fn clicks_after_scrolling_select_the_row_under_the_pointer() {
    // Five rows of entries fit; the sixth needs scrolling.
    let mut harness = Harness::scanned_sized(100, 10).await;
    harness.select("empty").await;
    let row = harness.row_of("copy-b.bin");
    harness.click(10, row).await;
    assert_eq!(harness.selected(), Some(harness.path("copy-b.bin")));
}

#[tokio::test]
async fn right_clicking_opens_a_menu_for_the_row_under_the_pointer_after_scrolling() {
    let mut harness = Harness::scanned_sized(100, 12).await;
    let row = harness.row_of("copy-a.bin");
    // Scrolling moves the selection three rows and the view with it.
    harness.scroll_down(10, row).await;
    harness.scroll_down(10, row).await;
    let row = harness.row_of("copy-b.bin");
    harness.right_click(10, row).await;
    assert_eq!(harness.selected(), Some(harness.path("copy-b.bin")));
    assert_eq!(harness.app.mode, AppMode::Menu);
    let screen = harness.screen();
    assert!(
        screen.contains("Copy path…") && screen.contains("Mark"),
        "{screen}"
    );
    // Its items act on that row: space marks it, as it does in the list.
    harness.press("<space>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.app.marked.contains(&harness.path("copy-b.bin")));
    assert_eq!(harness.app.marked.len(), 1);
}

#[tokio::test]
async fn clicks_outside_the_list_rows_do_nothing() {
    // Wide enough for Miller's list column to show whole names, whichever
    // entry a platform sorts first.
    const WIDTH: u16 = 160;
    for miller in [false, true] {
        let mut harness = Harness::scanned_sized(WIDTH, 30).await;
        if miller {
            harness.app.toggle_layout();
        }
        harness.draw();
        let row = harness.row_of("copy-a.bin");
        let selected = harness.selected();
        // Beside the list: the details panel, or Miller's preview column.
        harness.right_click(WIDTH - 2, row).await;
        assert_eq!(
            harness.app.mode,
            AppMode::Normal,
            "{miller} right click aside"
        );
        harness.click(WIDTH - 2, row + 1).await;
        assert_eq!(harness.selected(), selected, "{miller} click aside");
        // The border under the list and the status bar below it. The
        // list's own border may offer what can be done here, but never
        // anything for a row.
        let rows = harness.app.list_rows.get();
        let inside = rows.x + 2;
        // Key hints on the status bar are buttons, so aim between them.
        let blank = (0..WIDTH)
            .rev()
            .find(|&x| harness.app.hits.at(x, 29).is_none())
            .expect("a blank cell on the status bar");
        for (x, y) in [(inside, rows.bottom()), (blank, 29)] {
            harness.click(x, y).await;
            harness.click(x, y).await;
            harness.right_click(x, y).await;
            let menu = harness.app.menu.as_ref().map(|menu| menu.title.clone());
            assert!(
                menu.as_deref().is_none_or(|title| title == "Here"),
                "{miller} row {y}: {menu:?}"
            );
            harness.press("<esc>").await;
            assert_eq!(harness.selected(), selected, "{miller} row {y}");
            assert_eq!(harness.app.nav.view_root, harness.root(), "{miller} {y}");
            assert!(harness.app.marked.is_empty(), "{miller} {y}");
        }
        // A row inside the list still works.
        harness.right_click(inside, row).await;
        assert_eq!(harness.app.mode, AppMode::Menu, "{miller}");
        harness.press("<space>").await;
        assert_eq!(harness.app.marked.len(), 1, "{miller}");
        // The parent column beside Miller's list is not the list either: a
        // right click there neither moves nor offers anything.
        if miller {
            harness.app.marked.clear();
            harness.right_click(rows.x - 2, row).await;
            assert_eq!(harness.app.mode, AppMode::Normal);
            assert_eq!(harness.app.nav.view_root, harness.root());
            assert!(harness.app.marked.is_empty());
        }
    }
}

// --- Changing files keeps the rest of the scan --------------------------

/// The size shown for `name` in the tree, as opposed to the details pane.
fn size_on_screen(harness: &Harness, name: &str) -> String {
    let screen = harness.screen();
    let after = screen
        .lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(name)?;
            (before.contains("├─") || before.contains("└─")).then_some(after)
        })
        .next()
        .unwrap_or_else(|| panic!("{name} is not a tree row:\n{screen}"));
    after
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

#[tokio::test]
async fn b_switches_between_disk_usage_and_apparent_sizes_without_rescanning() {
    let mut harness = Harness::scanned().await;
    std::fs::write(harness.path("small.txt"), b"0123456789").unwrap();
    harness.press("R").await;
    harness.select("small.txt").await;
    let on_disk = size_on_screen(&harness, "small.txt");
    assert_ne!(on_disk, "10 B", "a 10-byte file occupies a whole block");

    harness.press("b").await;
    assert_eq!(size_on_screen(&harness, "small.txt"), "10 B");
    assert!(
        harness.screen().contains(" apparent · "),
        "{}",
        harness.screen()
    );
    assert_eq!(harness.selected(), Some(harness.path("small.txt")));
    // A rescan keeps the chosen measure.
    harness.press("R").await;
    assert_eq!(size_on_screen(&harness, "small.txt"), "10 B");

    harness.press("b").await;
    assert_eq!(size_on_screen(&harness, "small.txt"), on_disk);
}

#[tokio::test]
async fn pasting_into_a_subdirectory_updates_sizes_in_place() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    let before = harness.app.tree.as_ref().unwrap().root.size;
    harness.select("copy-a.bin").await;
    harness.press("y").await;
    harness.select("src").await;
    harness.press("<enter>p").await;
    assert!(harness.path("src/copy-a.bin").is_file());
    assert_eq!(harness.app.path, root, "the scan root is unchanged");
    assert!(
        harness.screen().contains("copy-a.bin"),
        "{}",
        harness.screen()
    );
    let tree = harness.app.tree.as_ref().unwrap();
    let copied = tree.find(&harness.path("src/copy-a.bin")).unwrap().size;
    assert!(copied > 0);
    assert_eq!(tree.root.size, before + copied);
    assert_eq!(
        tree.find(&harness.path("src")).unwrap().file_count(),
        3,
        "nested/deep.txt, modified.rs and the copy"
    );
    // Nothing else was rescanned away: the sibling still has its size.
    harness.press("<bs>").await;
    assert_eq!(size_on_screen(&harness, "copy-b.bin"), "8.19 kB");
}

#[tokio::test]
async fn renaming_updates_the_entry_in_place() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-b.bin").await;
    harness.press("r<c-u>").await;
    harness.type_text("renamed.bin").await;
    harness.press("<enter>").await;
    assert!(harness.path("renamed.bin").is_file());
    let screen = harness.screen();
    assert!(
        screen.contains("renamed.bin") && !screen.contains("copy-b.bin"),
        "{screen}"
    );
    assert_eq!(size_on_screen(&harness, "renamed.bin"), "8.19 kB");
}

#[tokio::test]
async fn creating_a_file_adds_it_in_place() {
    let mut harness = Harness::scanned().await;
    let files = harness.app.tree.as_ref().unwrap().root.file_count();
    harness.press("a").await;
    harness.type_text("notes.txt").await;
    harness.press("<enter>").await;
    assert!(harness.path("notes.txt").is_file());
    assert!(
        harness.screen().contains("notes.txt"),
        "{}",
        harness.screen()
    );
    assert_eq!(
        harness.app.tree.as_ref().unwrap().root.file_count(),
        files + 1
    );
}

#[tokio::test]
async fn an_invalid_name_keeps_the_prompt_open_with_the_reason() {
    let mut harness = Harness::scanned().await;
    harness.press("a").await;
    harness.type_text("a/b").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.mode, AppMode::CreatingFile);
    assert!(
        harness.screen().contains("Name cannot contain '/'"),
        "{}",
        harness.screen()
    );
    // Fixing the name in the same prompt creates the file. A backslash is an
    // ordinary character on Unix and a separator on Windows.
    let fixed = if cfg!(windows) {
        "fixed"
    } else {
        "back\\slash"
    };
    harness.press("<bs><bs><bs>").await;
    harness.type_text(fixed).await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.path(fixed).is_file());
}

#[tokio::test]
async fn unread_directories_are_listed_in_the_background() {
    let mut harness = Harness::scanned().await;
    // A quick listing, as before a scan finishes: subdirectories are unread.
    let quick = gravityfile_scan::quick_list(harness.root(), None).unwrap();
    harness.app.install_tree(quick);
    harness.app.has_full_scan = false;
    harness.app.view_changed();
    harness.press("v").await;
    harness.select("src").await;
    harness.press_unsettled("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
    assert!(
        !harness.app.listings.is_empty(),
        "the listing runs off the UI thread"
    );
    assert!(
        harness.screen().contains("(loading…)"),
        "{}",
        harness.screen()
    );
    harness.settle().await;
    assert!(harness.app.listings.is_empty());
    assert!(
        harness.screen().contains("modified.rs"),
        "{}",
        harness.screen()
    );
}

/// The quick listing of the fixture, as before a scan finishes, with a finished
/// scan of `src` kept in the cache. Returns that scan's size for `src`.
async fn quick_listing_with_a_cached_scan_of_src() -> (Harness, u64) {
    // Wide enough for Miller's list column to show whole names.
    let mut harness = Harness::scanned_sized(160, 30).await;
    let quick = gravityfile_scan::quick_list(harness.root(), None).unwrap();
    harness.app.install_tree(quick);
    harness.app.has_full_scan = false;
    harness.app.view_changed();
    let src = harness.path("src");
    let scan = gravityfile_scan::JwalkScanner::new()
        .scan(
            &gravityfile_core::ScanConfig::new(&src),
            tokio_util::sync::CancellationToken::new(),
        )
        .expect("scan src");
    let size = scan.root.size;
    assert!(size > 0);
    harness
        .app
        .scanned_cache
        .as_mut()
        .unwrap()
        .insert(src, std::sync::Arc::new(scan));
    (harness, size)
}

#[tokio::test]
async fn entering_a_directory_with_a_cached_scan_copies_it_off_the_ui_thread() {
    let (mut harness, size) = quick_listing_with_a_cached_scan_of_src().await;
    let src = harness.path("src");
    harness.press("v").await;
    harness.select("src").await;
    harness.press_unsettled("<enter>").await;
    assert_eq!(harness.app.nav.view_root, src);
    // Nothing was copied while handling the key: the directory is still
    // empty, loading, and the copy is running on the blocking pool.
    let node = harness.app.tree.as_ref().unwrap().find(&src).unwrap();
    assert!(node.children.is_empty());
    assert!(
        harness
            .app
            .listings
            .contains(&(super::state::ListingFor::Children, src.clone()))
    );
    assert!(
        harness.screen().contains("(loading…)"),
        "{}",
        harness.screen()
    );

    // The result arrives through the listing channel, with the scan's data.
    harness.settle().await;
    assert!(harness.app.listings.is_empty());
    let tree = harness.app.tree.as_ref().unwrap();
    let node = tree.find(&src).unwrap();
    assert_eq!(node.size, size);
    assert!(tree.find(&src.join("nested/deep.txt")).is_some());
    assert!(
        harness.screen().contains("modified.rs"),
        "{}",
        harness.screen()
    );
    // The cache still holds the scan for other visits.
    assert!(
        harness
            .app
            .scanned_cache
            .as_ref()
            .unwrap()
            .contains_key(&src)
    );
}

#[tokio::test]
async fn a_cached_scan_is_ordered_as_chosen_even_when_the_order_changes_meanwhile() {
    let (mut harness, _) = quick_listing_with_a_cached_scan_of_src().await;
    let src = harness.path("src");
    harness.press("v").await;
    harness.select("src").await;
    harness.press_unsettled("<enter>").await;
    assert!(harness.app.listings.iter().any(|(_, dir)| *dir == src));
    // The order changes while the copy, made in the previous one, is on its way.
    harness.app.sort_mode = SortMode::NameDescending;
    harness.settle().await;
    let node = harness.app.tree.as_ref().unwrap().find(&src).unwrap();
    let names: Vec<_> = node.children.iter().map(|c| c.file_name()).collect();
    assert_eq!(names, ["nested", "modified.rs"]);
}

#[tokio::test]
async fn a_listing_in_flight_follows_a_change_of_size_measure() {
    let (mut harness, _) = quick_listing_with_a_cached_scan_of_src().await;
    let src = harness.path("src");
    harness.press("v").await;
    harness.select("src").await;
    harness.press_unsettled("<enter>").await;
    assert!(harness.app.listings.iter().any(|(_, dir)| *dir == src));
    // The measure changes while the copy, made in the previous one, is on its way.
    harness.app.toggle_size_mode();
    harness.settle().await;
    let wanted = harness.app.scanned_cache.as_ref().unwrap()[&src].root.size;
    let shown = harness.app.tree.as_ref().unwrap().find(&src).unwrap().size;
    assert_eq!(shown, wanted);
    let apparent = harness.app.apparent_size;
    harness.app.toggle_size_mode();
    assert_ne!(apparent, harness.app.apparent_size);
    let back = harness.app.tree.as_ref().unwrap().find(&src).unwrap().size;
    assert_eq!(
        back,
        harness.app.scanned_cache.as_ref().unwrap()[&src].root.size
    );
}

#[tokio::test]
async fn a_cached_scan_arriving_after_the_tree_moved_on_is_not_applied() {
    let (mut harness, _) = quick_listing_with_a_cached_scan_of_src().await;
    let src = harness.path("src");
    let (_outside, far) = outside_dir("far.txt");
    harness.press("v").await;
    harness.select("src").await;
    harness.press_unsettled("<enter>").await;
    assert!(harness.app.listings.iter().any(|(_, dir)| *dir == src));
    // Navigation moves on before the copy is delivered.
    harness.app.go_to(far.clone());
    harness.settle().await;
    let tree = harness.app.tree.as_ref().unwrap();
    assert_eq!(tree.root_path, far);
    assert!(tree.find(&src).is_none());
    assert!(harness.screen().contains("far.txt"), "{}", harness.screen());
    assert!(harness.app.error.is_none());
}

#[tokio::test]
async fn a_cached_scan_does_not_replace_newer_scan_data_that_arrived_first() {
    let (mut harness, _) = quick_listing_with_a_cached_scan_of_src().await;
    let src = harness.path("src");
    harness.press("v").await;
    harness.select("src").await;
    harness.press_unsettled("<enter>").await;
    assert!(harness.app.listings.iter().any(|(_, dir)| *dir == src));
    // The directory changes and a full scan reports before the copy of the
    // older scan is delivered.
    std::fs::write(src.join("added.bin"), vec![0u8; 20_000]).unwrap();
    let newer = harness.scan_of_fixture();
    harness
        .app
        .handle_scan_result(super::ScanResult::ScanComplete(Ok(Box::new(newer))));
    harness.settle().await;
    let tree = harness.app.tree.as_ref().unwrap();
    assert!(
        tree.find(&src.join("added.bin")).is_some(),
        "the older copy replaced the newer scan"
    );
}

#[tokio::test]
async fn full_scans_are_recorded_and_the_header_shows_growth_since_the_last() {
    use gravityfile_core::history::{self, Record};
    let mut harness = Harness::scanned().await;
    let place = tempfile::tempdir().unwrap();
    let file = place.path().join("history.jsonl");
    let mut earlier = Record::of(harness.app.tree.as_ref().unwrap());
    earlier.at -= std::time::Duration::from_secs(86_400);
    earlier.size -= 1_000;
    history::append(&file, &earlier).unwrap();
    harness.app.history_file = Some(file.clone());

    harness.press("R").await;
    assert!(
        harness.screen().contains("+1.00 kB since"),
        "{}",
        harness.screen()
    );
    let records = history::read(&file, Some(harness.root())).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].size, earlier.size + 1_000);
}

#[tokio::test]
async fn rescanning_a_subdirectory_keeps_the_rest_of_the_scan() {
    let mut harness = Harness::scanned().await;
    let root = harness.root().to_path_buf();
    harness.select("src").await;
    harness.press("<enter>").await;
    std::fs::write(harness.path("src/added.bin"), vec![0u8; 50_000]).unwrap();
    harness.press("R").await;
    assert_eq!(harness.app.path, root);
    assert!(
        harness.screen().contains("added.bin"),
        "{}",
        harness.screen()
    );
    harness.press("<bs>").await;
    assert_eq!(size_on_screen(&harness, "copy-a.bin"), "8.19 kB");
}

#[tokio::test]
async fn an_operation_during_a_scan_leaves_the_scan_running() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-b.bin").await;
    harness.press_unsettled("R").await;
    assert!(harness.app.scan_rx.is_some(), "a full scan is running");
    let scan = harness.app.scan_token.clone();
    harness.press_unsettled("dy").await;
    assert!(harness.app.op_rx.is_some(), "the delete is running");
    assert!(
        !scan.is_cancelled(),
        "starting the delete must not cancel the scan"
    );
    harness.settle().await;
    assert!(!harness.path("copy-b.bin").exists());
    assert!(!harness.tree_shows("copy-b.bin"), "{}", harness.screen());
    assert!(harness.screen().contains("copy-a.bin"));
}

// --- Themes ------------------------------------------------------------------

#[tokio::test]
async fn the_theme_picker_previews_each_theme_and_esc_puts_the_old_one_back() {
    let mut harness = Harness::scanned_sized(120, 30).await;
    let before = harness.app.theme.name.clone();
    harness.press("t").await;
    assert_eq!(harness.app.mode, AppMode::ThemePicker);
    assert!(harness.screen().contains("Theme"), "{}", harness.screen());
    harness.press("j").await;
    let previewed = harness.app.theme.name.clone();
    assert_ne!(previewed, before);
    assert!(harness.screen().contains(&previewed));
    harness.press("<Esc>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert_eq!(harness.app.theme.name, before);
    assert_eq!(harness.app.user_settings.theme, before);
}

#[tokio::test]
async fn choosing_a_theme_keeps_it_in_the_settings() {
    let mut harness = Harness::scanned_sized(120, 30).await;
    harness.press("tG<Enter>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert_eq!(harness.app.theme.name, "ansi");
    assert_eq!(harness.app.user_settings.theme, "ansi");
    harness.press(":").await;
    harness.type_text("theme nord").await;
    harness.press("<Enter>").await;
    assert_eq!(harness.app.theme.name, "nord");
    assert_eq!(harness.app.user_settings.theme, "nord");
}

#[tokio::test]
async fn clicking_a_theme_previews_it_and_clicking_outside_undoes_it() {
    let mut harness = Harness::scanned_sized(120, 30).await;
    let before = harness.app.theme.name.clone();
    harness.press("t").await;
    let (column, row) = harness.position_of("dracula");
    harness.click(column, row).await;
    assert_eq!(harness.app.theme.name, "dracula");
    harness.click(2, 20).await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert_eq!(harness.app.theme.name, before);
}

// --- Copying paths --------------------------------------------------------

#[tokio::test]
async fn c_copies_the_selected_path_and_its_parts() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("c").await;
    assert_eq!(harness.app.mode, AppMode::Menu);
    assert!(
        harness.screen().contains("Relative path"),
        "{}",
        harness.screen()
    );
    harness.press("c").await;
    let path = harness.path("copy-a.bin").display().to_string();
    assert_eq!(harness.app.last_copied.as_deref(), Some(path.as_str()));
    // Tests never reach the system clipboard, so it goes through the
    // terminal, which is what happens over SSH.
    assert_eq!(
        harness.app.pending_osc52.as_deref(),
        Some(crate::clipboard::osc52(&path).as_str())
    );
    assert!(
        harness.screen().contains("Copied path"),
        "{}",
        harness.screen()
    );

    for (key, expected) in [
        ("f", "copy-a.bin".to_string()),
        ("n", "copy-a".to_string()),
        ("d", harness.root().display().to_string()),
        ("r", "copy-a.bin".to_string()),
    ] {
        harness.press(&format!("c{key}")).await;
        assert_eq!(
            harness.app.last_copied.as_deref(),
            Some(expected.as_str()),
            "{key}"
        );
    }
    // Esc leaves without copying anything.
    harness.app.last_copied = None;
    harness.press("c<esc>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert_eq!(harness.app.last_copied, None);
}

#[tokio::test]
async fn copying_with_marks_copies_every_marked_path_one_per_line() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("<space>").await;
    harness.select("copy-b.bin").await;
    harness.press("<space>").await;
    harness.press("cf").await;
    let copied = harness.app.last_copied.clone().unwrap();
    let mut names: Vec<&str> = copied.lines().collect();
    names.sort_unstable();
    assert_eq!(names, ["copy-a.bin", "copy-b.bin"]);
}

#[tokio::test]
async fn the_context_menu_copies_a_path_from_a_row_in_a_subdirectory() {
    let mut harness = Harness::scanned().await;
    harness.select("src").await;
    harness.press("<enter>").await;
    let row = harness.row_of("modified.rs");
    harness.right_click(10, row).await;
    // Copy path… opens the copy menu, and r copies relative to the scan.
    harness.press("cr").await;
    let expected = std::path::Path::new("src").join("modified.rs");
    assert_eq!(
        harness.app.last_copied.as_deref(),
        Some(expected.to_str().unwrap())
    );
    assert_eq!(harness.app.mode, AppMode::Normal);
}

// --- Running commands -----------------------------------------------------

#[tokio::test]
async fn bang_runs_a_command_here_with_the_selection_filled_in() {
    let mut harness = Harness::scanned().await;
    harness.select("copy-a.bin").await;
    harness.press("!").await;
    assert_eq!(harness.app.mode, AppMode::ShellPrompt);
    assert!(harness.screen().contains("! "), "{}", harness.screen());
    harness.type_text("wc -c %f").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    let run = harness.app.last_shell.clone().expect("a command to run");
    let file = harness.path("copy-a.bin");
    let text = file.to_str().unwrap();
    // `cmd` on Windows takes a double-quoted path, a POSIX shell a shell-quoted one.
    let quoted = if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        shlex::try_quote(text).unwrap().into_owned()
    };
    assert_eq!(run.line, Some(format!("wc -c {quoted}")));
    assert_eq!(run.dir, harness.root());
    assert!(
        run.env
            .iter()
            .any(|(name, value)| *name == "GRAV_FILE" && std::path::Path::new(value) == file)
    );
    // The app suspends for it, waits for Enter, and reads the directory again.
    assert!(harness.app.pending_suspend_command.take().is_some());
    assert!(harness.app.pending_suspend_wait);
    assert_eq!(
        harness.app.refresh_after_suspend.as_deref(),
        Some(harness.root())
    );
}

#[tokio::test]
async fn an_empty_command_opens_a_shell_and_esc_runs_nothing() {
    let mut harness = Harness::scanned().await;
    harness.press("!<esc>").await;
    assert_eq!(harness.app.mode, AppMode::Normal);
    assert!(harness.app.pending_suspend_command.is_none());

    harness.press("!<enter>").await;
    let run = harness.app.last_shell.clone().expect("a shell to run");
    assert_eq!(run.line, None);
    assert!(harness.app.pending_suspend_command.take().is_some());
    // An interactive shell has its own prompt; there is nothing to wait for.
    assert!(!harness.app.pending_suspend_wait);
}

// --- The mouse ------------------------------------------------------------

#[tokio::test]
async fn clicking_a_view_tab_shows_that_view() {
    use super::state::View;
    use crate::ui::hit::Target;
    let mut harness = Harness::scanned().await;
    let tab = harness
        .app
        .hits
        .area_of(&Target::ViewTab(View::Errors))
        .expect("an errors tab");
    harness.click(tab.x + 1, tab.y).await;
    assert_eq!(harness.app.view, View::Errors);
    let tab = harness
        .app
        .hits
        .area_of(&Target::ViewTab(View::Explorer))
        .unwrap();
    harness.click(tab.x + 1, tab.y).await;
    assert_eq!(harness.app.view, View::Explorer);
}

#[tokio::test]
async fn clicking_a_path_segment_goes_up_and_selects_where_you_were() {
    let mut harness = Harness::scanned().await;
    harness.select("src").await;
    harness.press("<enter>").await;
    harness.select("nested").await;
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src/nested"));
    let (x, y) = harness.position_of("› src");
    harness.click(x + 2, y).await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
    assert_eq!(harness.selected(), Some(harness.path("src/nested")));
}

#[tokio::test]
async fn clicking_a_key_hint_presses_its_key() {
    let mut harness = Harness::scanned().await;
    let (x, y) = harness.position_of("? help");
    assert_eq!(y, 29, "hints are on the status bar");
    harness.click(x, y).await;
    assert_eq!(harness.app.mode, AppMode::Help);
    // A click anywhere closes help again.
    harness.click(50, 10).await;
    assert_eq!(harness.app.mode, AppMode::Normal);
}

#[tokio::test]
async fn the_wheel_moves_through_the_list_under_the_pointer() {
    let mut harness = Harness::scanned().await;
    harness.press("g").await;
    let first = harness.app.nav.tree_state.selected;
    let row = harness.row_of("copy-a.bin");
    harness.scroll_down(10, row).await;
    assert_eq!(harness.app.nav.tree_state.selected, first + 3);
    harness.scroll_up(10, row).await;
    assert_eq!(harness.app.nav.tree_state.selected, first);
    // Over the status bar the wheel does nothing.
    harness.scroll_down(10, 29).await;
    assert_eq!(harness.app.nav.tree_state.selected, first);
}

#[tokio::test]
async fn clicking_the_scrollbar_jumps_through_a_long_list() {
    use crate::ui::hit::{Pane, Target};
    let mut harness = Harness::scanned_sized(100, 10).await;
    let (track, _) = harness
        .app
        .hits
        .hit_where(|target| {
            matches!(
                target,
                Target::Scrollbar {
                    pane: Pane::Tree,
                    ..
                }
            )
        })
        .expect("a scrollbar beside a list longer than the pane");
    harness.click(track.x, track.bottom() - 1).await;
    assert_eq!(
        harness.app.nav.tree_state.selected,
        harness.app.cached_tree_len - 1,
        "the bottom of the track is the end of the list"
    );
    harness.click(track.x, track.y).await;
    assert_eq!(harness.app.nav.tree_state.selected, 0);
}

// --- Selecting ------------------------------------------------------------

#[tokio::test]
async fn ctrl_a_marks_everything_here_and_star_inverts() {
    let mut harness = Harness::scanned().await;
    let here = harness.app.entries_here();
    assert!(here.len() > 2);
    harness.press("<c-a>").await;
    assert_eq!(harness.app.marked.len(), here.len());
    harness.select("copy-a.bin").await;
    harness.press("<space>*").await;
    assert_eq!(
        harness.app.marked.iter().collect::<Vec<_>>(),
        [&harness.path("copy-a.bin")]
    );
}

#[tokio::test]
async fn dot_shows_and_hides_dotfiles_and_remembers_it() {
    let mut harness = Harness::scanned().await;
    std::fs::write(harness.path(".hidden-file"), b"secret").unwrap();
    harness.press("R").await;
    assert!(!harness.tree_shows(".hidden-file"));
    harness.press(".").await;
    assert!(harness.app.user_settings.show_hidden);
    assert!(harness.tree_shows(".hidden-file"), "{}", harness.screen());
    harness.press(".").await;
    assert!(!harness.app.user_settings.show_hidden);
    assert!(!harness.tree_shows(".hidden-file"), "{}", harness.screen());
}

// --- Completing what is typed -------------------------------------------

#[tokio::test]
async fn tab_completes_directories_in_the_go_to_prompt() {
    let mut harness = Harness::scanned().await;
    for name in ["alpha-one", "alpha-two"] {
        std::fs::create_dir(harness.path(name)).unwrap();
    }
    harness.press("<c-g><c-u>").await;
    harness.type_text("sr").await;
    harness.press("<tab>").await;
    assert_eq!(harness.app.input_state.as_ref().unwrap().buffer(), "src/");
    harness.press("<tab>").await;
    assert_eq!(
        harness.app.input_state.as_ref().unwrap().buffer(),
        "src/nested/"
    );

    // Several: what they share, and the choices beneath.
    harness.press("<c-u>").await;
    harness.type_text("al").await;
    harness.press("<tab>").await;
    assert_eq!(harness.app.input_state.as_ref().unwrap().buffer(), "alpha-");
    let screen = harness.screen();
    assert!(
        screen.contains("alpha-one/") && screen.contains("alpha-two/"),
        "{screen}"
    );
    // Typing on puts the choices away, and Enter goes there.
    harness.type_text("t").await;
    assert!(!harness.screen().contains("alpha-one/"));
    harness.press("<tab><enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("alpha-two"));
}

#[tokio::test]
async fn the_command_palette_suggests_commands_and_completes_them() {
    let mut harness = Harness::scanned().await;
    harness.press(":").await;
    assert!(
        harness.screen().contains("Commands"),
        "{}",
        harness.screen()
    );
    harness.type_text("the").await;
    let screen = harness.screen();
    assert!(
        screen.contains("theme") && screen.contains("Choose a theme"),
        "{screen}"
    );
    assert!(!screen.contains("Show duplicate files"), "{screen}");
    harness.press("<tab>").await;
    assert_eq!(harness.app.command_input.buffer(), "theme ");
    harness.press("<enter>").await;
    assert_eq!(harness.app.mode, AppMode::ThemePicker);
    harness.press("<esc>").await;

    // After cd, Tab completes a directory.
    harness.press(":").await;
    harness.type_text("cd sr").await;
    harness.press("<tab>").await;
    assert_eq!(harness.app.command_input.buffer(), "cd src/");
    harness.press("<enter>").await;
    assert_eq!(harness.app.nav.view_root, harness.path("src"));
}
