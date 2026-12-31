//! Community interactions on gizlet.io: likes, 1–5 star ratings, and comments/replies.
//!
//! Public comment pages (`GET /api/v1/gizlets/{repo}/comments`) use the Store's normal public
//! client and work signed out. Account actions (`/api/v1/me/*`) go through
//! [`gizlet_account::Device::authorized`], which sends the device's session only to the official
//! site without following redirects and cleans up expired sessions on 401.

use super::{encode, repo_path, Error, Rating, Store};
use gizlet_account::gizlet_io::{other, JSON_LIMIT};
use serde::{Deserialize, Serialize};

/// Character limit enforced when composing comments on the handheld (server ceiling is 2000).
pub const MAX_HANDHELD_COMMENT_CHARS: usize = 500;

/// Result of `PUT|DELETE /api/v1/me/likes/{repo}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct LikeState {
    #[serde(default)]
    pub repo: String,
    pub liked: bool,
    #[serde(default)]
    pub likes: u64,
}

/// Result of `GET|PUT /api/v1/me/ratings/{repo}` (and `clear_rating`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct MyRating {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub stars: Option<u8>,
    #[serde(default)]
    pub rating: Option<Rating>,
}

/// Author metadata attached to a [`Comment`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CommentAuthor {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub github_login: Option<String>,
    #[serde(default)]
    pub developer: bool,
}

impl CommentAuthor {
    pub fn display_name(&self) -> &str {
        if !self.name.trim().is_empty() {
            self.name.trim()
        } else if let Some(login) = self.github_login.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            login
        } else {
            "?"
        }
    }
}

/// One comment or reply as returned by `GET /api/v1/gizlets/{repo}/comments` and
/// `POST /api/v1/me/comments/{repo}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Comment {
    pub id: u64,
    #[serde(default)]
    pub parent_id: Option<u64>,
    #[serde(default)]
    pub author: CommentAuthor,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub replies: Vec<Comment>,
}

/// One page of top-level comments (newest first), each carrying its replies (oldest first).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CommentsPage {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub count: u64,
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

impl Store {
    /// Repositories liked by the signed-in account (`GET /api/v1/me/likes`, up to 1000).
    pub fn liked_repos(&self) -> Result<Vec<String>, Error> {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            likes: Vec<String>,
        }
        let bytes = self.device.authorized(reqwest::Method::GET, "/api/v1/me/likes", None)?;
        let resp: Resp = serde_json::from_slice(&bytes).map_err(other)?;
        Ok(resp.likes)
    }

    /// Likes (`liked = true`) or unlikes `repo` as the signed-in account (idempotent on the server).
    pub fn set_liked(&self, repo: &str, liked: bool) -> Result<LikeState, Error> {
        let repo = repo_path(repo)?;
        let path = format!("/api/v1/me/likes/{repo}");
        let method = if liked { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        let bytes = self.device.authorized(method, &path, None)?;
        serde_json::from_slice(&bytes).map_err(other)
    }

    /// The signed-in account's rating of `repo`, alongside the gizlet's aggregate rating.
    pub fn my_rating(&self, repo: &str) -> Result<MyRating, Error> {
        let repo = repo_path(repo)?;
        let path = format!("/api/v1/me/ratings/{repo}");
        let bytes = self.device.authorized(reqwest::Method::GET, &path, None)?;
        serde_json::from_slice(&bytes).map_err(other)
    }

    /// Sets or updates the signed-in account's rating of `repo` to `stars` (`1..=5`).
    pub fn set_rating(&self, repo: &str, stars: u8) -> Result<MyRating, Error> {
        if !(1..=5).contains(&stars) {
            return Err(Error::Api {
                status: 400,
                code: "bad_request".into(),
                message: "stars must be between 1 and 5".into(),
            });
        }
        let repo = repo_path(repo)?;
        let path = format!("/api/v1/me/ratings/{repo}");
        let body = serde_json::json!({ "stars": stars }).to_string();
        let bytes = self.device.authorized(reqwest::Method::PUT, &path, Some(body))?;
        serde_json::from_slice(&bytes).map_err(other)
    }

    /// Clears the signed-in account's rating of `repo` and refreshes the aggregate rating.
    pub fn clear_rating(&self, repo: &str) -> Result<MyRating, Error> {
        let repo = repo_path(repo)?;
        let path = format!("/api/v1/me/ratings/{repo}");
        self.device.authorized(reqwest::Method::DELETE, &path, None)?;
        match self.my_rating(repo) {
            Ok(fresh) => Ok(fresh),
            Err(e @ Error::Api { status: 401, .. }) => Err(e),
            Err(_) => Ok(MyRating { repo: repo.to_string(), stars: None, rating: None }),
        }
    }

    /// Public comments page for `repo` (works signed out).
    pub fn comments(&self, repo: &str, cursor: Option<&str>) -> Result<CommentsPage, Error> {
        let repo = repo_path(repo)?;
        let mut url = format!("{}/v1/gizlets/{repo}/comments", self.api());
        if let Some(cursor) = cursor.filter(|c| !c.is_empty()) {
            url.push_str("?cursor=");
            url.push_str(&encode(cursor));
        }
        let bytes = self.get_json(&url, JSON_LIMIT)?;
        serde_json::from_slice(&bytes).map_err(other)
    }

    /// IDs of the signed-in account's own non-deleted comments on `repo`.
    pub fn my_comments(&self, repo: &str) -> Result<Vec<u64>, Error> {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            comments: Vec<u64>,
        }
        let repo = repo_path(repo)?;
        let path = format!("/api/v1/me/comments/{repo}");
        let bytes = self.device.authorized(reqwest::Method::GET, &path, None)?;
        let resp: Resp = serde_json::from_slice(&bytes).map_err(other)?;
        Ok(resp.comments)
    }

    /// Posts a new top-level comment (`parent_id = None`) or reply (`parent_id = Some(id)`).
    pub fn post_comment(&self, repo: &str, body: &str, parent_id: Option<u64>) -> Result<Comment, Error> {
        let repo = repo_path(repo)?;
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(Error::Api {
                status: 400,
                code: "empty".into(),
                message: "write something".into(),
            });
        }
        let path = format!("/api/v1/me/comments/{repo}");
        let payload = match parent_id {
            Some(pid) => serde_json::json!({ "body": trimmed, "parent_id": pid }),
            None => serde_json::json!({ "body": trimmed }),
        };
        let bytes = self.device.authorized(reqwest::Method::POST, &path, Some(payload.to_string()))?;
        serde_json::from_slice(&bytes).map_err(other)
    }

    /// Deletes one of the signed-in account's own comments or replies.
    pub fn delete_comment(&self, id: u64) -> Result<(), Error> {
        let path = format!("/api/v1/me/comments/{id}");
        self.device.authorized(reqwest::Method::DELETE, &path, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_page_with_deleted_parent_and_replies() {
        let raw = r#"{
            "repo": "github.com/gizlet/elements",
            "count": 23,
            "next_cursor": "85",
            "comments": [
                {
                    "id": 108,
                    "parent_id": null,
                    "deleted": false,
                    "created_at": "2026-12-31T05:10:00.000Z",
                    "author": { "name": "小林同学", "image": null, "github_login": null, "developer": false },
                    "body": "流畅",
                    "replies": [
                        {
                            "id": 109,
                            "parent_id": 108,
                            "deleted": false,
                            "created_at": "2026-12-31T06:10:00.000Z",
                            "author": { "name": "gizlet", "image": null, "github_login": "gizlet", "developer": true },
                            "body": "谢谢"
                        }
                    ]
                },
                {
                    "id": 97,
                    "parent_id": null,
                    "deleted": true,
                    "created_at": "2026-12-28T00:00:00.000Z",
                    "author": { "name": "", "image": null, "github_login": null, "developer": false },
                    "body": null,
                    "replies": []
                }
            ]
        }"#;
        let page: CommentsPage = serde_json::from_str(raw).unwrap();
        assert_eq!(page.count, 23);
        assert_eq!(page.next_cursor.as_deref(), Some("85"));
        assert_eq!(page.comments.len(), 2);
        assert_eq!(page.comments[0].replies.len(), 1);
        assert!(page.comments[0].replies[0].author.developer);
        assert!(page.comments[1].deleted);
        assert_eq!(page.comments[1].body, None);
    }

    #[test]
    fn parses_my_rating_with_null_stars() {
        let raw = r#"{"repo":"gizlet.io/alice/game","stars":null,"rating":{"average":4.5,"count":12}}"#;
        let r: MyRating = serde_json::from_str(raw).unwrap();
        assert_eq!(r.stars, None);
        assert_eq!(r.rating.unwrap().count, 12);
    }
}
