//! Store community interaction state and controller input:
//! inline likes, 1–5 star rating sheet, dedicated comments/replies page,
//! sign-in prompt sheet, and delete confirmation dialog.

use super::{App, Category, Page};
use crate::i18n::T;
use crate::input::{Action, Input};
use crate::keyboard::Keyboard;
use crate::storefront::{CommentRow, DetailFocus, Note};
use gizlet_packages::store::{Error, MAX_HANDHELD_COMMENT_CHARS};

/// Modal sheet or dialog shown over `Page::StoreDetail` or `Page::StoreComments`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommunitySheet {
    /// Bottom 1–5 star picker.
    Rate { stars: u8 },
    /// Sign-in prompt shown when a signed-out user tries to like, rate, or comment/reply.
    SignInPrompt {
        /// `0` = Go to Settings → Gizlet Account, `1` = Cancel.
        focus: usize,
    },
    /// Confirmation dialog before deleting one of the user's own comments or replies.
    DeleteComment {
        id: u64,
        excerpt: String,
        /// `0` = Delete, `1` = Cancel (defaults to `1`).
        focus: usize,
    },
}

impl App {
    /// Activates cell `col` (`0` = Like, `1` = Rate, `2` = Comments) in the detail page's
    /// interactive facts strip.
    pub(super) fn store_detail_activate_community(&mut self, col: usize) {
        let Some(detail) = self.store.detail.as_ref() else { return };
        if !detail.community_enabled() {
            return;
        }
        match col {
            2 => self.open_store_comments(false),
            0 | 1 if self.store.account.is_none() => {
                self.community_sheet = Some(CommunitySheet::SignInPrompt { focus: 0 });
            }
            0 => {
                if self.store.toggle_like() == Some(true) {
                    self.like_pop_at = self.time;
                }
            }
            1 => {
                let stars = detail.my_rating.unwrap_or(3).clamp(1, 5);
                self.community_sheet = Some(CommunitySheet::Rate { stars });
            }
            _ => {}
        }
    }

    /// Opens `Page::StoreComments` for the currently open Store detail page.
    pub(super) fn open_store_comments(&mut self, from_teaser: bool) {
        let title = self
            .store
            .detail
            .as_ref()
            .and_then(|d| d.summary())
            .map(|s| s.name_for(self.lang_code()).to_string())
            .unwrap_or_else(|| self.t(T::Store).to_string());
        if self.store.open_comments(title, from_teaser) {
            self.push(Page::StoreComments);
        }
    }

    /// Handles controller input while a [`CommunitySheet`] is open.
    pub(super) fn community_sheet_input(&mut self, input: &Input) {
        let Some(sheet) = self.community_sheet.clone() else { return };
        for &action in &input.pressed {
            match sheet {
                CommunitySheet::Rate { stars } => {
                    let saving = self.store.detail.as_ref().is_some_and(|d| d.rating_pending);
                    if saving {
                        return;
                    }
                    match action {
                        Action::Left => {
                            self.community_sheet = Some(CommunitySheet::Rate { stars: stars.saturating_sub(1).max(1) });
                            return;
                        }
                        Action::Right => {
                            self.community_sheet = Some(CommunitySheet::Rate { stars: (stars + 1).min(5) });
                            return;
                        }
                        Action::B => {
                            self.community_sheet = None;
                            return;
                        }
                        Action::X => {
                            if self.store.detail.as_ref().and_then(|d| d.my_rating).is_some() {
                                let _ = self.store.clear_rating();
                            }
                            return;
                        }
                        Action::A => {
                            let _ = self.store.set_rating(stars);
                            return;
                        }
                        _ => {}
                    }
                }
                CommunitySheet::SignInPrompt { focus } => match action {
                    Action::Left | Action::Right => {
                        self.community_sheet = Some(CommunitySheet::SignInPrompt { focus: 1 - focus.min(1) });
                        return;
                    }
                    Action::B => {
                        self.community_sheet = None;
                        return;
                    }
                    Action::A => {
                        self.community_sheet = None;
                        if focus == 0 {
                            self.open_settings_cat_focus(Category::Account, true);
                        }
                        return;
                    }
                    _ => {}
                },
                CommunitySheet::DeleteComment { id, ref excerpt, focus } => match action {
                    Action::Left | Action::Right => {
                        self.community_sheet = Some(CommunitySheet::DeleteComment {
                            id,
                            excerpt: excerpt.clone(),
                            focus: 1 - focus.min(1),
                        });
                        return;
                    }
                    Action::B => {
                        self.community_sheet = None;
                        return;
                    }
                    Action::A => {
                        self.community_sheet = None;
                        if focus == 0 {
                            let _ = self.store.delete_comment(id);
                        }
                        return;
                    }
                    _ => {}
                },
            }
        }
    }

    /// Handles controller input on `Page::StoreComments`.
    pub(super) fn store_comments_input(&mut self, input: &Input) {
        for &action in &input.pressed {
            match action {
                Action::B => {
                    self.store.close_comments();
                    self.pages.pop();
                    return;
                }
                Action::Up => self.store.move_comments(-1),
                Action::Down => self.store.move_comments(1),
                Action::Y => {
                    self.start_comment_compose(None);
                    return;
                }
                Action::A => {
                    let signed_in = self.store.account.is_some();
                    let row = self
                        .store
                        .comments
                        .as_ref()
                        .and_then(|v| v.rows(signed_in).get(v.focus).copied());
                    match row {
                        Some(CommentRow::Compose) => {
                            self.start_comment_compose(None);
                            return;
                        }
                        Some(CommentRow::ExpandReplies { thread_id, .. }) => {
                            self.store.expand_comment_thread(thread_id);
                        }
                        Some(row @ CommentRow::Comment { id, .. }) => {
                            let reply_ctx = self.store.comments.as_ref().and_then(|v| {
                                let c = v.comment_at(row)?;
                                Some((id, c.author.display_name().to_string(), c.body.clone().unwrap_or_default()))
                            });
                            if let Some(ctx) = reply_ctx {
                                self.start_comment_compose(Some(ctx));
                                return;
                            }
                        }
                        None => {}
                    }
                }
                Action::X => {
                    let signed_in = self.store.account.is_some();
                    let target = self.store.comments.as_ref().and_then(|v| {
                        let row = *v.rows(signed_in).get(v.focus)?;
                        match row {
                            CommentRow::Comment { id, own: true, .. } => {
                                let excerpt = v.comment_at(row).and_then(|c| c.body.clone()).unwrap_or_default();
                                Some((id, excerpt))
                            }
                            _ => None,
                        }
                    });
                    if let Some((id, excerpt)) = target {
                        self.community_sheet = Some(CommunitySheet::DeleteComment { id, excerpt, focus: 1 });
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn start_comment_compose(&mut self, reply: Option<(u64, String, String)>) {
        if self.store.account.is_none() {
            self.community_sheet = Some(CommunitySheet::SignInPrompt { focus: 0 });
            return;
        }
        let Some(view) = self.store.comments.as_ref() else { return };
        let repo = view.repo.clone();
        let lang = self.lang();
        let kb = match reply {
            Some((parent_id, author, quote)) => {
                let title = T::StoreReplyTitle.fmt(lang, &[&author]);
                Keyboard::reply(title, repo, parent_id, author, quote)
            }
            None => {
                let title = T::StoreCommentTitle.fmt(lang, &[&view.title]);
                Keyboard::comment(title, repo)
            }
        };
        self.keyboard = Some(kb);
    }

    /// Validates and submits a comment or reply from the on-screen keyboard, keeping the
    /// keyboard open while posting or on error so typed text is never lost.
    pub(super) fn submit_store_comment(&mut self, repo: String, parent_id: Option<u64>, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            let msg = self.t(T::StoreCommentEmpty).to_string();
            if let Some(kb) = self.keyboard.as_mut() {
                kb.feedback = Some(msg);
            }
            return;
        }
        if trimmed.chars().count() > MAX_HANDHELD_COMMENT_CHARS {
            let msg = self.t(T::StoreCommentTooLong).to_string();
            if let Some(kb) = self.keyboard.as_mut() {
                kb.feedback = Some(msg);
            }
            return;
        }
        if self.store.account.is_none() {
            self.keyboard = None;
            self.community_sheet = Some(CommunitySheet::SignInPrompt { focus: 0 });
            return;
        }
        if let Some(kb) = self.keyboard.as_mut() {
            kb.submitting = true;
            kb.feedback = None;
        }
        if !self.store.post_comment(&repo, trimmed.to_string(), parent_id) {
            if let Some(kb) = self.keyboard.as_mut() {
                kb.submitting = false;
            }
        }
    }

    /// Maps Store community API errors to localized handheld messages.
    pub(super) fn community_error_text(&self, error: &Error) -> String {
        let l = self.lang();
        match error {
            Error::Api { status: 401, .. } => T::StoreSessionExpired.get(l).to_string(),
            Error::Api { code, .. } => match code.as_str() {
                "own_gizlet" => T::StoreOwnGizlet.get(l).to_string(),
                "empty" => T::StoreCommentEmpty.get(l).to_string(),
                "too_long" => T::StoreCommentTooLong.get(l).to_string(),
                "rate_limited" => T::StoreCommentRateLimited.get(l).to_string(),
                "no_parent" => T::StoreCommentNoParent.get(l).to_string(),
                "thread_full" => T::StoreCommentThreadFull.get(l).to_string(),
                _ => self.store_error_text(error),
            },
            _ => self.store_error_text(error),
        }
    }

    /// Handles community [`Note`]s returned by `Storefront::poll()`.
    pub(super) fn handle_community_note(&mut self, note: Note) {
        let l = self.lang();
        match note {
            Note::SessionExpired => {
                self.community_sheet = None;
                if self.keyboard.as_ref().is_some_and(Keyboard::is_comment) {
                    self.keyboard = None;
                }
                self.toast(T::StoreSessionExpired.get(l).to_string());
            }
            Note::CommunityFailed(error) => {
                if matches!(self.community_sheet, Some(CommunitySheet::Rate { .. })) {
                    self.community_sheet = None;
                }
                self.store_last_error = Some(error.to_string());
                self.toast(self.community_error_text(&error));
            }
            Note::RatingUpdated(Some(stars)) => {
                if matches!(self.community_sheet, Some(CommunitySheet::Rate { .. })) {
                    self.community_sheet = None;
                }
                self.toast(T::StoreRatedToast.fmt(l, &[&stars.to_string()]));
            }
            Note::RatingUpdated(None) => {
                if matches!(self.community_sheet, Some(CommunitySheet::Rate { .. })) {
                    self.community_sheet = None;
                }
                self.toast(T::StoreRateCleared.get(l).to_string());
            }
            Note::CommentPosted { is_reply } => {
                if self.keyboard.as_ref().is_some_and(Keyboard::is_comment) {
                    self.keyboard = None;
                }
                let msg = if is_reply { T::StoreReplyPosted } else { T::StoreCommentPosted };
                self.toast(msg.get(l).to_string());
            }
            Note::CommentPostFailed(error) => {
                self.store_last_error = Some(error.to_string());
                let msg = self.community_error_text(&error);
                if let Some(kb) = self.keyboard.as_mut().filter(|k| k.is_comment()) {
                    kb.submitting = false;
                    kb.feedback = Some(msg);
                } else {
                    self.toast(msg);
                }
            }
            Note::CommentDeleted => {
                self.toast(T::StoreCommentDeleted.get(l).to_string());
            }
            _ => {}
        }
    }

    /// Ensures comment submission keyboards, signed-in sheets, and `Page::StoreComments`
    /// stay consistent if the account is invalidated, signed out, or the Store is left.
    pub(super) fn reconcile_community_modals(&mut self) {
        if self.page() == Page::StoreComments && self.store.comments.is_none() {
            self.pages.pop();
        }
        let signed_in = self.store.account.is_some();
        if !signed_in
            && matches!(
                self.community_sheet,
                Some(CommunitySheet::Rate { .. } | CommunitySheet::DeleteComment { .. })
            )
        {
            self.community_sheet = None;
        }
        let still_posting = signed_in && self.store.comments.as_ref().is_some_and(|c| c.posting);
        if self.keyboard.as_ref().is_some_and(|k| k.is_comment() && k.submitting) && !still_posting {
            let msg = (!signed_in).then(|| self.t(T::StoreSessionExpired).to_string());
            if let Some(kb) = self.keyboard.as_mut() {
                kb.submitting = false;
                if kb.feedback.is_none() {
                    kb.feedback = msg;
                }
            }
        }
    }

    /// True if the active detail focus sits on the Community strip or Comments teaser.
    #[allow(dead_code)]
    pub(super) fn detail_on_community(&self) -> bool {
        self.store
            .detail
            .as_ref()
            .is_some_and(|d| matches!(d.focus, DetailFocus::Community(_) | DetailFocus::CommentsTeaser))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storefront::{CommentsView, DetailView, Load};
    use gizlet_packages::store::{Comment, CommentAuthor, Summary};
    use std::collections::HashSet;

    fn press(action: Action) -> Input {
        Input { pressed: vec![action], ..Input::default() }
    }

    fn test_app(name: &str) -> (App, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("gizlet-community-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::with_prefix(dir.clone(), None);
        app.store.disable_network_for_test();
        (app, dir)
    }

    fn sample_summary(repo: &str) -> Summary {
        serde_json::from_value(serde_json::json!({
            "repo": repo, "id": "dev.example.demo", "name": "Demo",
            "likes": 4, "comments": 1, "fame": 10
        }))
        .unwrap()
    }

    fn attach_detail(app: &mut App, repo: &str) {
        app.push(Page::StoreDetail);
        app.store.detail = Some(DetailView {
            repo: repo.into(),
            preview: Some(sample_summary(repo)),
            data: Load::Loading,
            focus: DetailFocus::Community(0),
            viewer: None,
            about_step: 0,
            about_steps: Default::default(),
            qr: None,
            channel: None,
            my_rating: None,
            my_rating_fetched: false,
            rating_pending: false,
            like_pending: false,
            comments_preview: Load::Loading,
            comments_preview_fetched: false,
            community_col: 0,
        });
    }

    fn fake_account() -> gizlet_account::Account {
        gizlet_account::Account {
            origin: "https://gizlet.io".into(),
            user_id: "u1".into(),
            name: "Mae".into(),
            email: "mae@example.com".into(),
            expires_at: None,
        }
    }

    #[test]
    fn signed_out_like_and_rate_prompt_sign_in_and_jump_to_account_settings() {
        let (mut app, dir) = test_app("sign-in-prompt");
        attach_detail(&mut app, "github.com/o/demo");
        assert!(app.store.account.is_none());

        app.store_detail_activate_community(0);
        assert_eq!(app.community_sheet, Some(CommunitySheet::SignInPrompt { focus: 0 }));

        // Pressing Right moves to Cancel, B closes.
        app.community_sheet_input(&press(Action::Right));
        assert_eq!(app.community_sheet, Some(CommunitySheet::SignInPrompt { focus: 1 }));
        app.community_sheet_input(&press(Action::B));
        assert_eq!(app.community_sheet, None);

        // Activating Rate opens prompt again; A on focus 0 jumps straight to Settings -> Account.
        app.store_detail_activate_community(1);
        assert_eq!(app.community_sheet, Some(CommunitySheet::SignInPrompt { focus: 0 }));
        app.community_sheet_input(&press(Action::A));
        assert_eq!(app.community_sheet, None);
        assert_eq!(app.page(), Page::Settings);
        assert_eq!(app.focused_category(), Category::Account);
        assert!(app.focus.in_content);

        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rating_sheet_clamps_stars_and_respects_cancel() {
        let (mut app, dir) = test_app("rating-sheet");
        app.store.account = Some(fake_account());
        attach_detail(&mut app, "github.com/o/demo");
        app.store.detail.as_mut().unwrap().my_rating = Some(4);

        app.store_detail_activate_community(1);
        assert_eq!(app.community_sheet, Some(CommunitySheet::Rate { stars: 4 }));

        app.community_sheet_input(&press(Action::Right));
        app.community_sheet_input(&press(Action::Right));
        assert_eq!(app.community_sheet, Some(CommunitySheet::Rate { stars: 5 }));

        for _ in 0..8 {
            app.community_sheet_input(&press(Action::Left));
        }
        assert_eq!(app.community_sheet, Some(CommunitySheet::Rate { stars: 1 }));

        app.community_sheet_input(&press(Action::B));
        assert_eq!(app.community_sheet, None);

        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn comment_validation_and_post_failure_keep_keyboard_text_intact() {
        let (mut app, dir) = test_app("comment-errors");
        app.store.account = Some(fake_account());
        let repo = "github.com/o/demo".to_string();
        app.keyboard = Some(Keyboard::comment("Comment".into(), repo.clone()));

        // Blank comment sets inline feedback and keeps keyboard open.
        app.submit_store_comment(repo.clone(), None, "   ".into());
        assert!(app.keyboard.as_ref().unwrap().feedback.is_some());
        assert!(!app.keyboard.as_ref().unwrap().submitting);

        // Over 500 chars sets inline feedback and keeps keyboard open.
        let long = "a".repeat(MAX_HANDHELD_COMMENT_CHARS + 1);
        app.keyboard.as_mut().unwrap().text = long.clone();
        app.submit_store_comment(repo.clone(), None, long);
        assert!(app.keyboard.as_ref().unwrap().feedback.is_some());
        assert_eq!(app.keyboard.as_ref().unwrap().text.chars().count(), MAX_HANDHELD_COMMENT_CHARS + 1);

        // Valid text enters submitting state; CommentPostFailed clears submitting & preserves text.
        app.keyboard.as_mut().unwrap().text = "Great game!".into();
        app.keyboard.as_mut().unwrap().submitting = true;
        app.handle_community_note(Note::CommentPostFailed(Error::Api {
            status: 429,
            code: "rate_limited".into(),
            message: "slow down".into(),
        }));
        let kb = app.keyboard.as_ref().expect("keyboard stays open on failure");
        assert!(!kb.submitting);
        assert_eq!(kb.text, "Great game!");
        assert_eq!(kb.feedback.as_deref(), Some(app.t(T::StoreCommentRateLimited)));

        // SessionExpired closes keyboard & sheet and emits dedicated toast.
        app.community_sheet = Some(CommunitySheet::Rate { stars: 3 });
        app.handle_community_note(Note::SessionExpired);
        assert!(app.keyboard.is_none());
        assert!(app.community_sheet.is_none());
        assert!(app.toasts.iter().any(|t| t.text == app.t(T::StoreSessionExpired)));

        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn delete_comment_dialog_defaults_to_cancel_and_only_appears_for_own_comments() {
        let (mut app, dir) = test_app("delete-comment");
        app.store.account = Some(fake_account());
        let mut my_ids = HashSet::new();
        my_ids.insert(10);
        app.push(Page::StoreComments);
        app.store.comments = Some(CommentsView {
            repo: "github.com/o/demo".into(),
            title: "Demo".into(),
            icon_url: None,
            comments: Load::Ready(vec![
                Comment {
                    id: 10,
                    parent_id: None,
                    author: CommentAuthor { name: "Mae".into(), ..Default::default() },
                    body: Some("Mine".into()),
                    deleted: false,
                    created_at: "2026-12-30T00:00:00Z".into(),
                    replies: vec![Comment {
                        id: 11,
                        parent_id: Some(10),
                        author: CommentAuthor { name: "Other".into(), ..Default::default() },
                        body: Some("Theirs".into()),
                        deleted: false,
                        created_at: "2026-12-30T00:05:00Z".into(),
                        replies: Vec::new(),
                    }],
                },
            ]),
            total_count: 2,
            next_cursor: None,
            loading_more: false,
            my_ids,
            expanded_threads: HashSet::new(),
            focus: 1, // own top-level comment
            body_step: 0,
            body_steps: std::cell::Cell::new(0),
            from_teaser: false,
            posting: false,
        });

        // X on own comment opens delete dialog defaulting to Cancel (focus = 1).
        app.store_comments_input(&press(Action::X));
        assert_eq!(
            app.community_sheet,
            Some(CommunitySheet::DeleteComment { id: 10, excerpt: "Mine".into(), focus: 1 })
        );
        // Pressing A immediately cancels without deleting.
        app.community_sheet_input(&press(Action::A));
        assert_eq!(app.community_sheet, None);

        // Move down to someone else's reply (row 2): X does nothing.
        app.store_comments_input(&press(Action::Down));
        assert_eq!(app.store.comments.as_ref().unwrap().focus, 2);
        app.store_comments_input(&press(Action::X));
        assert_eq!(app.community_sheet, None);

        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn account_invalidation_while_posting_unlocks_comment_editor_and_keeps_draft() {
        let (mut app, dir) = test_app("invalidation-unlocks-editor");
        app.store.account = Some(fake_account());
        let repo = "github.com/o/demo".to_string();
        let mut kb = Keyboard::comment("Comment".into(), repo.clone());
        kb.text = "Draft text".into();
        kb.submitting = true;
        app.keyboard = Some(kb);
        app.community_sheet = Some(CommunitySheet::Rate { stars: 4 });

        // Account check / Wi-Fi Access invalidates account without Note::SessionExpired.
        app.store.forget_account();
        app.reconcile_community_modals();

        assert_eq!(app.community_sheet, None);
        let kb = app.keyboard.as_ref().expect("draft keyboard preserved");
        assert!(!kb.submitting, "editor must not stay frozen");
        assert_eq!(kb.text, "Draft text");
        assert_eq!(kb.feedback.as_deref(), Some(app.t(T::StoreSessionExpired)));

        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }
}
