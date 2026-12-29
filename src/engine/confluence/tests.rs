//! Everything here runs against an imitation, so it shows what the app does, and not whether the
//! real Confluence answers in this way.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::SigningKey;

use super::*;
use crate::{confluence::fake::Fake, engine::tests::Fixture, history::CommitFilter};

const PAGE: &str = "7";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n one";
const OTHER_PNG: &[u8] = b"\x89PNG\r\n\x1a\n two";
const TWO: &str = "<p local-id=\"a\">First</p><p local-id=\"b\">Second</p>";

struct Linked {
    f: Fixture,
    fake: Fake,
}

fn image(name: &str) -> String {
    format!("<ac:image><ri:attachment ri:filename=\"{name}\" /></ac:image>")
}

impl Linked {
    /// A project with a profile, and a page in Confluence.
    async fn new(xhtml: &str) -> Self {
        let f = Fixture::new().await;
        let fake = Fake::start().await;
        fake.save(PAGE, "The Page", xhtml);
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key();
        let password = "correct horse battery".to_string().into();
        let key = STANDARD.encode(key.to_bytes());
        f.engine.setup_password(password, &key).await.unwrap();
        let token = "token-1234".to_string().into();
        f.engine
            .save_confluence_profile("work", &fake.site(), "me@example.com", token)
            .await
            .unwrap();
        Self { f, fake }
    }

    async fn import(&self) -> DocumentWriteResult {
        self.try_import("page.md").await.unwrap()
    }

    async fn try_import(&self, rel_path: &str) -> Result<DocumentWriteResult> {
        let url = self.fake.url(PAGE);
        self.f
            .engine
            .import_confluence_page("proj", &url, None, rel_path)
            .await
    }

    fn text(&self) -> String {
        self.f.read("proj/page.md")
    }

    async fn state(&self) -> SyncState {
        let state = self.f.engine.sync_state("proj", "page.md").await;
        state.unwrap().unwrap()
    }

    async fn check(&self) -> SyncStatus {
        let engine = &self.f.engine;
        engine
            .check_confluence_page("proj", "page.md")
            .await
            .unwrap();
        self.state().await.status
    }

    async fn write(&self, old: &str, new: &str) -> String {
        let text = self.text();
        assert!(text.contains(old), "{text}");
        let text = text.replace(old, new);
        let engine = &self.f.engine;
        let written = engine
            .update_document("proj", "page.md", &text, None, "")
            .await;
        written.unwrap().hash
    }

    async fn hash(&self) -> String {
        let read = self.f.engine.read_document("proj", "page.md").await;
        read.unwrap().hash
    }

    async fn request(&self) -> PublishRequest {
        PublishRequest {
            expected_hash: self.hash().await,
            base_version: self.state().await.base_version.unwrap(),
            ..PublishRequest::default()
        }
    }

    async fn publish(&self) -> Result<SyncState> {
        let request = self.request().await;
        let engine = &self.f.engine;
        engine.publish_document("proj", "page.md", &request).await
    }

    fn page(&self) -> crate::confluence::fake::FakePage {
        self.fake.model().pages[PAGE].clone()
    }

    async fn sql<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        let handle = self.f.engine.get_project_handle("proj").await.unwrap();
        let conn = handle.conn.lock().await;
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    async fn execute(&self, sql: &str) {
        let handle = self.f.engine.get_project_handle("proj").await.unwrap();
        handle.conn.lock().await.execute_batch(sql).unwrap();
    }
}

#[tokio::test]
async fn an_import_writes_the_page_its_files_and_its_link_in_one_commit() {
    let l = Linked::new(&format!("<p>Hello</p>{}", image("a b.png"))).await;
    l.fake.attach(PAGE, "a b.png", PNG);
    l.fake.attach(PAGE, "unused.png", PNG);
    let url = l.fake.url(PAGE);
    let preview =
        l.f.engine
            .preview_confluence_page("proj", &url, None)
            .await
            .unwrap();
    assert_eq!(
        (preview.filename.as_str(), preview.version),
        ("The Page.md", 1)
    );
    assert!(l.f.all("proj").await.is_empty());

    let before = l.f.summaries().await.len();
    let doc = l.import().await;
    assert_eq!(doc.title, "The Page");
    let text = l.text();
    for line in [
        format!("confluence_url: {url}\n"),
        "confluence_page_id: \"7\"\n".to_string(),
        "confluence_profile: work\n".to_string(),
        "space_key: ENG\n".to_string(),
    ] {
        assert!(text.contains(&line), "{line} is not in {text}");
    }
    let assets = l.f.assets();
    assert_eq!(assets.len(), 1, "{assets:?}");
    let asset = assets.first().unwrap();
    assert!(
        asset.ends_with("-a b.png") || asset.ends_with("-a-b.png"),
        "{asset}"
    );
    assert!(text.contains("](./_assets/page/"), "{text}");
    assert_eq!(
        std::fs::read(l.f.path(&format!("proj/{asset}"))).unwrap(),
        PNG
    );

    let summaries = l.f.summaries().await;
    assert_eq!(summaries.len(), before + 1);
    assert_eq!(summaries[0], "Import from Confluence, version 1");
    assert_eq!(l.state().await.status, SyncStatus::InSync);
    assert_eq!(
        l.sql::<String>("SELECT kind FROM confluence_events").await,
        "imported"
    );
    l.f.assert_consistent("proj").await;

    let again = l.try_import("again.md").await.unwrap_err();
    assert!(
        matches!(&again, EngineError::AlreadyLinked(path) if path == "page.md"),
        "{again}"
    );
}

#[tokio::test]
async fn a_failed_import_leaves_nothing() {
    let l = Linked::new(&image("a.png")).await;
    l.fake.attach(PAGE, "a.png", PNG);
    l.fake.fail("GET", "/download", 500);
    assert!(l.try_import("page.md").await.is_err());
    assert!(l.f.all("proj").await.is_empty());
    assert!(l.f.assets().is_empty());
    assert_eq!(
        l.sql::<i64>("SELECT COUNT(*) FROM confluence_pages").await,
        0
    );
    l.import().await;
}

#[tokio::test]
async fn an_address_of_another_site_is_never_asked() {
    let l = Linked::new(TWO).await;
    let url = "https://evil.example/wiki/spaces/ENG/pages/7";
    let err =
        l.f.engine
            .preview_confluence_page("proj", url, None)
            .await
            .unwrap_err();
    assert!(err.to_string().contains("evil.example"), "{err}");
    assert_eq!(l.fake.count("GET"), 0);
}

#[tokio::test]
async fn only_a_visible_change_is_drift() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let text = l.text();
    assert_eq!(l.check().await, SyncStatus::InSync);

    let commented = "<p local-id=\"a\"><ac:inline-comment-marker ac:ref=\"c\">First</ac:inline-comment-marker></p><p local-id=\"b\">Second</p>";
    l.fake.save(PAGE, "The Page", commented);
    assert_eq!(l.check().await, SyncStatus::InSync);
    assert_eq!(l.state().await.base_version, Some(2));

    l.fake
        .save(PAGE, "The Page", &commented.replace("Second", "Changed"));
    assert_eq!(l.check().await, SyncStatus::Drifted);
    assert_eq!(l.state().await.remote_version, Some(3));
    l.write("First", "Mine").await;
    assert_eq!(l.state().await.status, SyncStatus::Diverged);
    l.write("Mine", "First").await;

    l.fake.save(PAGE, "The Page", commented);
    assert_eq!(l.check().await, SyncStatus::InSync);
    l.fake.save(PAGE, "New Title", commented);
    assert_eq!(l.check().await, SyncStatus::Drifted);
    assert_eq!(l.text(), text);
}

#[tokio::test]
async fn an_unfinished_edit_is_shown_and_only_replaced_on_request() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let edit = ("The Page".to_string(), "<p>half</p>".to_string());
    l.fake.model().drafts.insert(PAGE.into(), edit);
    assert_eq!(l.check().await, SyncStatus::InSync);
    assert!(l.state().await.has_remote_draft);
    let view = |draft| l.f.engine.confluence_view("proj", "page.md", draft);
    assert_eq!(view(true).await.unwrap().unwrap().body, "half");
    assert_eq!(view(false).await.unwrap().unwrap().body, "First\n\nSecond");

    l.write("First", "Mine").await;
    assert!(l.publish().await.is_err());
    assert_eq!(l.fake.count("PUT"), 0);
    let request = PublishRequest {
        replace_draft: true,
        ..l.request().await
    };
    l.f.engine
        .publish_document("proj", "page.md", &request)
        .await
        .unwrap();
    assert!(!l.state().await.has_remote_draft);
}

#[tokio::test]
async fn a_locked_vault_and_rejected_credentials_stop_requests() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.fake.fail("GET", "/pages/7", 401);
    let check = || l.f.engine.check_confluence_page("proj", "page.md");
    assert!(matches!(check().await, Err(EngineError::ConfluenceAuth(_))));
    assert!(l.state().await.last_error.is_some());
    let asked = l.fake.count("GET");
    assert!(matches!(check().await, Err(EngineError::ConfluenceAuth(_))));
    assert_eq!(
        l.fake.count("GET"),
        asked,
        "a rejected profile is not used again"
    );
    l.f.engine.test_confluence_profile("work").await.unwrap();
    check().await.unwrap();
    assert!(l.state().await.last_error.is_none());

    let asked = l.fake.count("GET");
    l.f.engine.auth().lock();
    assert!(matches!(check().await, Err(EngineError::VaultLocked)));
    assert_eq!(l.fake.count("GET"), asked);
    assert_eq!(l.state().await.status, SyncStatus::InSync);
}

#[tokio::test]
async fn only_old_checks_are_repeated() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let asked = l.fake.count("GET");
    l.f.engine.check_due_pages().await;
    assert_eq!(l.fake.count("GET"), asked);
    l.execute("UPDATE confluence_pages SET last_checked_at = '2020-01-01T00:00:00Z'")
        .await;
    l.fake.save(PAGE, "The Page", "<p>new</p>");
    l.f.engine.check_due_pages().await;
    assert_eq!(l.state().await.status, SyncStatus::Drifted);
}

#[tokio::test]
async fn changes_of_both_sides_are_merged_into_a_draft() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.write("First", "Mine").await;
    l.fake
        .save(PAGE, "The Page", &TWO.replace("Second", "Theirs"));
    l.check().await;
    let version = l.state().await.remote_version.unwrap();
    let engine = &l.f.engine;
    let stale = engine
        .merge_into_draft("proj", "page.md", &l.hash().await, version + 1)
        .await;
    assert!(matches!(stale, Err(EngineError::ConfluenceChanged)));

    let draft = engine
        .merge_into_draft("proj", "page.md", &l.hash().await, version)
        .await
        .unwrap();
    l.f.save(&draft).await.unwrap();
    let text = l.text();
    assert!(text.ends_with("Mine\n\nTheirs\n"), "{text}");
    assert_eq!(l.state().await.status, SyncStatus::Diverged);
    let hash = l.hash().await;
    let wrong = engine
        .resolve_drift("proj", "page.md", "old", version)
        .await;
    assert!(matches!(wrong, Err(EngineError::StaleVersion { .. })));
    engine
        .resolve_drift("proj", "page.md", &hash, version)
        .await
        .unwrap();
    assert_eq!(l.state().await.status, SyncStatus::LocalAhead);
    let again = engine
        .resolve_drift("proj", "page.md", &l.hash().await, version)
        .await;
    assert!(matches!(again, Err(EngineError::NotDrifted)));
}

#[tokio::test]
async fn a_conflict_must_be_solved_before_the_draft_is_saved() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.write("First", "Mine").await;
    l.fake
        .save(PAGE, "The Page", &TWO.replace("First", "Theirs"));
    l.check().await;
    let version = l.state().await.remote_version.unwrap();
    let hash = l.hash().await;
    let draft =
        l.f.engine
            .merge_into_draft("proj", "page.md", &hash, version)
            .await
            .unwrap();
    let content =
        l.f.engine
            .get_draft("proj", &draft)
            .await
            .unwrap()
            .draft
            .content;
    assert!(
        content.contains("<<<<<<< This document\nMine\n"),
        "{content}"
    );
    assert!(
        content.contains("======= Or in Confluence\nTheirs\n>>>>>>> Confluence\n"),
        "{content}"
    );
    assert!(matches!(
        l.f.save(&draft).await,
        Err(EngineError::MergeConflicts)
    ));
    assert!(l.text().contains("Mine"));
}

#[tokio::test]
async fn resolving_saves_a_new_picture_with_its_link_in_one_commit() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.fake.attach(PAGE, "new.png", PNG);
    l.fake
        .save(PAGE, "The Page", &format!("{TWO}{}", image("new.png")));
    l.check().await;
    let hash = l
        .write(
            "Second",
            "Second\n\n![new.png](confluence:new.png)\n\n![](confluence:gone.png)",
        )
        .await;
    assert!(l.publish().await.is_err(), "drift blocks publishing");

    let raw: Vec<u8> = l.sql("SELECT latest_enc FROM confluence_pages").await;
    assert!(!raw.windows(6).any(|part| part == b"Second"));
    let before = l.f.summaries().await.len();
    let settled =
        l.f.engine
            .resolve_drift("proj", "page.md", &hash, 2)
            .await
            .unwrap();
    assert_eq!(settled.unknown_files, ["gone.png"]);
    assert_eq!(l.f.assets().len(), 1);
    assert!(
        l.text().contains("![new.png](./_assets/page/"),
        "{}",
        l.text()
    );
    assert_eq!(l.f.summaries().await.len(), before + 1);

    let blocked = l.publish().await.unwrap_err();
    assert!(blocked.to_string().contains("gone.png"), "{blocked}");
    l.write("\n\n![](confluence:gone.png)", "").await;
    assert_eq!(l.state().await.status, SyncStatus::InSync);
    l.f.assert_consistent("proj").await;
}

#[tokio::test]
async fn taking_over_a_page_replaces_the_document() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let hash = l.write("First", "Mine").await;
    l.fake.save(PAGE, "New Title", "<p>Theirs</p>");
    l.check().await;
    l.f.engine
        .take_over_page("proj", "page.md", &hash, 2)
        .await
        .unwrap();
    let text = l.text();
    assert!(
        text.ends_with("\nTheirs\n") && text.contains("title: New Title\n"),
        "{text}"
    );
    assert_eq!(l.state().await.status, SyncStatus::InSync);
}

#[tokio::test]
async fn publishing_sends_only_the_change_and_then_nothing() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.write("First", "Mine").await;
    let preview = l.f.engine.preview_publish("proj", "page.md").await.unwrap();
    assert!(!preview.xhtml.is_empty() && preview.files.is_empty());
    assert_eq!(l.fake.count("PUT"), 0);

    let state = l.publish().await.unwrap();
    assert_eq!(
        (state.status, state.base_version),
        (SyncStatus::InSync, Some(2))
    );
    let page = l.page();
    assert_eq!(page.xhtml, "<p>Mine</p><p local-id=\"b\">Second</p>");
    let commit =
        l.f.engine
            .list_commits("proj", CommitFilter::default(), 1, None)
            .await
            .unwrap();
    let short = &commit.commits[0].hash[..8];
    assert_eq!(page.message, format!("Published from Cowrite {short}"));
    assert_eq!(l.check().await, SyncStatus::InSync);

    l.publish().await.unwrap();
    assert_eq!(l.fake.count("PUT"), 1);
    let stale = PublishRequest {
        expected_hash: "old".into(),
        ..l.request().await
    };
    let stale = l.f.engine.publish_document("proj", "page.md", &stale).await;
    assert!(matches!(stale, Err(EngineError::StaleVersion { .. })));
}

#[tokio::test]
async fn a_change_that_nobody_saw_is_not_overwritten() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.write("First", "Mine").await;
    l.fake
        .save(PAGE, "The Page", &TWO.replace("Second", "Theirs"));
    assert!(matches!(
        l.publish().await,
        Err(EngineError::ConfluenceChanged)
    ));
    assert_eq!(l.fake.count("PUT"), 0);
    assert!(l.page().xhtml.contains("Theirs"));
    assert_eq!(l.state().await.status, SyncStatus::Diverged);
}

#[tokio::test]
async fn a_new_comment_is_published_again() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.write("First", "Mine").await;
    let marker = "<ac:inline-comment-marker ac:ref=\"c\">Second</ac:inline-comment-marker>";
    l.fake
        .save(PAGE, "The Page", &TWO.replace("Second", marker));
    l.publish().await.unwrap();
    assert!(l.page().xhtml.contains(marker), "{}", l.page().xhtml);
}

#[tokio::test]
async fn a_lost_answer_does_not_hide_whether_the_page_was_published() {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.write("First", "Mine").await;
    l.fake.fail("PUT", "/pages/7", 504);
    let err = l.publish().await.unwrap_err().to_string();
    assert!(err.contains("Nothing was published"), "{err}");
    assert_eq!(l.state().await.status, SyncStatus::LocalAhead);

    l.fake.fail_with("PUT", "/pages/7", 504, true, vec![]);
    assert_eq!(l.publish().await.unwrap().status, SyncStatus::InSync);
    assert_eq!(l.page().version, 2);
}

#[tokio::test]
async fn a_changed_picture_is_uploaded_once() {
    let l = Linked::new(&image("a.png")).await;
    l.fake.attach(PAGE, "a.png", PNG);
    l.import().await;
    let asset = l.f.assets().pop_first().unwrap();
    std::fs::write(l.f.path(&format!("proj/{asset}")), OTHER_PNG).unwrap();
    l.f.engine.refresh_all().await.unwrap();
    l.publish().await.unwrap();
    let uploads = || {
        let model = l.fake.model();
        let sent = model.requests.iter().filter(|r| r.method == "PUT");
        sent.filter(|r| r.path.ends_with("/attachment")).count()
    };
    assert_eq!(uploads(), 1);
    assert_eq!(l.fake.model().files[PAGE][0].bytes, OTHER_PNG);
    assert_eq!(l.check().await, SyncStatus::InSync);
    l.write("The Page", "Other").await;
    l.publish().await.unwrap();
    assert_eq!(uploads(), 1);
}

#[tokio::test]
async fn a_publish_that_stopped_after_an_upload_can_be_repeated() {
    let l = Linked::new(&image("a.png")).await;
    l.fake.attach(PAGE, "a.png", PNG);
    l.import().await;
    let asset = l.f.assets().pop_first().unwrap();
    std::fs::write(l.f.path(&format!("proj/{asset}")), OTHER_PNG).unwrap();
    l.f.engine.refresh_all().await.unwrap();
    l.fake.fail("PUT", "/pages/7", 500);
    l.publish().await.unwrap_err();
    assert_eq!(l.check().await, SyncStatus::InSync, "the upload was ours");
    l.publish().await.unwrap();
    assert_eq!(l.check().await, SyncStatus::InSync);

    l.fake.attach(PAGE, "a.png", PNG);
    assert_eq!(l.check().await, SyncStatus::Drifted, "this one was not");
}

#[tokio::test]
async fn a_failed_list_of_files_after_publishing_is_no_drift() {
    let l = Linked::new(&format!("{TWO}{}", image("a.png"))).await;
    l.fake.attach(PAGE, "a.png", PNG);
    l.import().await;
    l.write("First", "Mine").await;
    // Once before the `PUT`, and once after it.
    l.fake.fail_with(
        "GET",
        "/attachments",
        429,
        false,
        vec![("retry-after", "0".into())],
    );
    let request = l.request().await;
    let publishing = l.f.engine.publish_document("proj", "page.md", &request);
    let failing = async {
        while l.fake.count("PUT") == 0 {
            tokio::task::yield_now().await;
        }
        l.fake.fail("GET", "/attachments", 500);
    };
    let (published, ()) = tokio::join!(publishing, failing);
    published.unwrap();
    assert_eq!(l.check().await, SyncStatus::InSync);
}

async fn with_pictures(l: &Linked) -> String {
    l.f.create("page.md", "text").await;
    let draft = l.f.open_draft("page.md").await.draft.draft_id;
    let mut links = String::new();
    for (name, bytes) in [("one.png", PNG), ("two.png", OTHER_PNG)] {
        let (_, markdown) = l.f.upload(&draft, name, bytes).await;
        links.push_str(&format!("\n\n{markdown}"));
    }
    l.f.type_text(&draft, &links).await;
    l.f.save(&draft).await.unwrap();
    l.hash().await
}

fn new_page(l: &Linked, hash: String, draft: bool) -> NewPage {
    NewPage {
        expected_hash: hash,
        parent_url: l.fake.url(PAGE),
        profile: None,
        draft,
    }
}

#[tokio::test]
async fn a_new_page_is_created_with_its_files() {
    let l = Linked::new(TWO).await;
    let hash = with_pictures(&l).await;
    let request = new_page(&l, hash, false);
    let state =
        l.f.engine
            .publish_new_page("proj", "page.md", &request)
            .await
            .unwrap();
    assert_eq!(state.status, SyncStatus::InSync);
    assert_eq!(l.fake.count("POST"), 1);
    assert_eq!(l.fake.model().files[&state.page_id].len(), 2);
    assert!(
        l.text()
            .contains(&format!("confluence_page_id: \"{}\"", state.page_id))
    );
    assert_eq!(l.check().await, SyncStatus::InSync);
    let request = new_page(&l, l.hash().await, false);
    let again =
        l.f.engine
            .publish_new_page("proj", "page.md", &request)
            .await;
    assert!(matches!(again, Err(EngineError::AlreadyLinked(_))));
}

#[tokio::test]
async fn a_failed_upload_to_a_new_page_is_repeated_on_the_same_page() {
    let l = Linked::new(TWO).await;
    let hash = with_pictures(&l).await;
    // The first file arrives, and the second does not.
    l.fake.fail_with(
        "PUT",
        "/child/attachment",
        429,
        false,
        vec![("retry-after", "0".into())],
    );
    let request = new_page(&l, hash, false);
    let publishing = l.f.engine.publish_new_page("proj", "page.md", &request);
    let failing = async {
        while l.fake.model().files.is_empty() {
            tokio::task::yield_now().await;
        }
        l.fake.fail("PUT", "/child/attachment", 500);
    };
    let (failed, ()) = tokio::join!(publishing, failing);
    failed.unwrap_err();
    let state = l.publish().await.unwrap();
    assert_eq!(state.status, SyncStatus::InSync);
    assert_eq!(l.fake.count("POST"), 1);
}

#[tokio::test]
async fn a_draft_page_can_be_updated_and_then_published() {
    let l = Linked::new(TWO).await;
    let hash = l.f.create("page.md", "text").await.hash;
    let request = new_page(&l, hash, true);
    let state =
        l.f.engine
            .publish_new_page("proj", "page.md", &request)
            .await
            .unwrap();
    assert_eq!(state.page_status, "draft");
    l.write("text", "more").await;
    let request = PublishRequest {
        draft: true,
        ..l.request().await
    };
    let state =
        l.f.engine
            .publish_document("proj", "page.md", &request)
            .await
            .unwrap();
    assert_eq!(
        (state.page_status.as_str(), state.status),
        ("draft", SyncStatus::InSync)
    );
    let state = l.publish().await.unwrap();
    assert_eq!(state.page_status, "current");
    let page = l.fake.model().pages[&state.page_id].clone();
    assert!(
        !page.is_draft && page.xhtml == "<p>more</p>",
        "{}",
        page.xhtml
    );
    let request = PublishRequest {
        draft: true,
        ..l.request().await
    };
    assert!(
        l.f.engine
            .publish_document("proj", "page.md", &request)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_draft_page_that_was_published_in_confluence_can_still_be_published() {
    let l = Linked::new(TWO).await;
    let hash = l.f.create("page.md", "text").await.hash;
    let request = new_page(&l, hash, true);
    let state =
        l.f.engine
            .publish_new_page("proj", "page.md", &request)
            .await
            .unwrap();
    l.fake
        .model()
        .pages
        .get_mut(&state.page_id)
        .unwrap()
        .is_draft = false;
    assert_eq!(l.check().await, SyncStatus::InSync);
    l.write("text", "more").await;
    l.publish().await.unwrap();
    assert_eq!(l.state().await.page_status, "current");
}

#[tokio::test]
async fn a_document_is_linked_by_keeping_or_replacing_it() {
    let l = Linked::new(TWO).await;
    let url = l.fake.url(PAGE);
    for (mode, status, end) in [
        (LinkMode::KeepDocument, SyncStatus::LocalAhead, "mine\n"),
        (
            LinkMode::ReplaceWithPage,
            SyncStatus::InSync,
            "First\n\nSecond\n",
        ),
    ] {
        let doc = l.f.create("page.md", "---\ntags: [x]\n---\nmine\n").await;
        let review =
            l.f.engine
                .review_link("proj", "page.md", &url, None)
                .await
                .unwrap();
        assert_eq!(review.document_hash, doc.hash);
        let linked =
            l.f.engine
                .link_confluence_page("proj", "page.md", &url, None, mode, &doc.hash)
                .await
                .unwrap();
        assert_eq!(l.state().await.status, status);
        let text = l.text();
        assert!(text.ends_with(end) && text.contains("tags: [x]"), "{text}");

        let unlinked =
            l.f.engine
                .unlink_confluence_page("proj", "page.md", &linked.hash)
                .await;
        let hash = unlinked.unwrap().hash;
        assert!(!l.text().contains("confluence"), "{}", l.text());
        assert!(!l.text().contains("space_key"));
        assert!(
            l.f.engine
                .sync_state("proj", "page.md")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            l.sql::<i64>("SELECT COUNT(*) FROM confluence_pages").await,
            0
        );
        l.f.engine
            .delete_document("proj", "page.md", Some(&hash))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_lost_or_moved_baseline_blocks_publishing_but_not_editing() {
    let l = Linked::new(TWO).await;
    let doc = l.import().await;
    l.f.engine
        .create_project("other", "Other", None)
        .await
        .unwrap();
    let request = l.request().await;
    l.execute("DELETE FROM confluence_pages").await;
    assert_eq!(l.state().await.status, SyncStatus::NeedsBaseline);
    let blocked =
        l.f.engine
            .publish_document("proj", "page.md", &request)
            .await;
    assert!(matches!(blocked, Err(EngineError::NeedsBaseline)));
    let hash = l.write("First", "Mine").await;

    let moved =
        l.f.engine
            .move_document_across_projects("proj", &doc.id, "other", "page.md", Some(&hash))
            .await
            .unwrap();
    let state =
        l.f.engine
            .sync_state("other", &moved.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(state.status, SyncStatus::NeedsBaseline);
}

#[tokio::test]
async fn a_copied_file_does_not_take_the_page() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let text = l.text();
    let copy = text
        .lines()
        .filter(|line| !line.starts_with("id:"))
        .collect::<Vec<_>>();
    l.f.create("copy.md", &copy.join("\n")).await;
    let state =
        l.f.engine
            .sync_state("proj", "copy.md")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(state.linked_to.as_deref(), Some("page.md"));
    assert_eq!(l.state().await.status, SyncStatus::InSync);
}

#[tokio::test]
async fn search_can_ask_for_linked_documents() {
    let l = Linked::new("<p>needle</p>").await;
    l.import().await;
    l.f.create("local.md", "needle").await;
    let grep = |synced| {
        l.f.engine.grep_documents(crate::engine::GrepRequest {
            pattern: "needle".into(),
            project: Some("proj".into()),
            subproject: None,
            tags: Vec::new(),
            path_prefix: None,
            confluence_synced: synced,
            ignore_case: false,
            limit: None,
        })
    };
    for (synced, paths) in [
        (Some(true), vec!["page.md"]),
        (Some(false), vec!["local.md"]),
        (None, vec!["local.md", "page.md"]),
    ] {
        let found = grep(synced).await.unwrap().matches;
        let mut found: Vec<&str> = found.iter().map(|m| m.rel_path.as_str()).collect();
        found.sort_unstable();
        assert_eq!(found, paths);
    }
    l.fake.save(PAGE, "The Page", "<p>secret needle</p>");
    l.check().await;
    l.f.engine.auth().lock();
    let found = grep(None).await.unwrap().matches;
    assert_eq!(found.iter().filter(|m| m.confluence_drift).count(), 1);
    assert!(found.iter().all(|m| !m.text.contains("secret")));
}

async fn drifted() -> Linked {
    let l = Linked::new(TWO).await;
    l.import().await;
    l.fake
        .save(PAGE, "The Page", &TWO.replace("Second", "Theirs"));
    l.check().await;
    l
}

#[tokio::test]
async fn a_merge_token_works_once_for_one_agent() {
    let l = drifted().await;
    let engine = &l.f.engine;
    let token = engine.create_merge_token("proj", "page.md").await.unwrap();
    let read = |token: String, handle: Option<String>| async move {
        engine
            .agent_drift("proj", "page.md", &token, handle.as_deref(), "bot")
            .await
    };
    let invalid = |result: Result<AgentDrift>| {
        assert!(matches!(result, Err(EngineError::MergeTokenInvalid)));
    };
    invalid(read("cwm_wrong".into(), None).await);
    let drift = read(token.token.clone(), None).await.unwrap();
    assert!(drift.remote.contains("Theirs") && drift.base.contains("Second"));
    let handle = drift.merge_handle;
    invalid(read(token.token.clone(), None).await);
    invalid(read(token.token.clone(), Some("cwh_other".into())).await);
    read(token.token.clone(), Some(handle.clone()))
        .await
        .unwrap();
    let state = engine
        .merge_token_state("proj", "page.md")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (state.status.as_str(), state.agent.as_deref()),
        ("active", Some("bot"))
    );
    let stored: String = l.sql("SELECT token_mac FROM merge_tokens").await;
    assert!(!token.token.contains(&stored));

    let hash = l.write("Second", "Theirs").await;
    let agent = CommitInfo::agent("bot", "");
    let resolve = |handle: String| {
        let (token, hash, agent) = (token.token.clone(), hash.clone(), &agent);
        async move {
            engine
                .resolve_drift_as_agent("proj", "page.md", &token, &handle, &hash, agent)
                .await
        }
    };
    assert!(matches!(
        resolve("cwh_other".into()).await,
        Err(EngineError::MergeTokenInvalid)
    ));
    resolve(handle.clone()).await.unwrap();
    assert_eq!(l.state().await.status, SyncStatus::InSync);
    assert_eq!(l.fake.count("PUT"), 0);
    let author: String = l
        .sql("SELECT author_type || ':' || author_name FROM confluence_events WHERE kind = 'resolved'")
        .await;
    assert_eq!(author, "agent:bot");
    let state = engine
        .merge_token_state("proj", "page.md")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.status, "used");
    invalid(read(token.token.clone(), Some(handle)).await);
}

#[tokio::test]
async fn an_old_merge_token_is_rejected() {
    let l = drifted().await;
    let engine = &l.f.engine;
    let new = || async {
        engine
            .create_merge_token("proj", "page.md")
            .await
            .unwrap()
            .token
    };
    let read = |token: String| async move {
        engine
            .agent_drift("proj", "page.md", &token, None, "bot")
            .await
    };
    let first = new().await;
    let second = new().await;
    assert!(matches!(
        read(first).await,
        Err(EngineError::MergeTokenInvalid)
    ));
    engine.revoke_merge_token("proj", "page.md").await.unwrap();
    assert!(matches!(
        read(second).await,
        Err(EngineError::MergeTokenInvalid)
    ));

    let expired = new().await;
    l.execute("UPDATE merge_tokens SET expires_at = '2020-01-01T00:00:00Z'")
        .await;
    assert!(matches!(
        read(expired).await,
        Err(EngineError::MergeTokenInvalid)
    ));
    let extended = new().await;
    l.execute("UPDATE merge_tokens SET expires_at = '2999-01-01T00:00:00Z'")
        .await;
    assert!(matches!(
        read(extended).await,
        Err(EngineError::MergeTokenInvalid)
    ));

    let token = new().await;
    l.fake.save(PAGE, "The Page", "<p>again</p>");
    l.check().await;
    assert!(matches!(
        read(token).await,
        Err(EngineError::ConfluenceChanged)
    ));
    let token = new().await;
    engine.auth().lock();
    assert!(matches!(read(token).await, Err(EngineError::VaultLocked)));
}

#[tokio::test]
async fn titles_of_cards_are_loaded_once_and_stored_encrypted() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let url = l.fake.url(PAGE);
    let content = format!("---\nconfluence_profile: work\n---\n::card[{url}]\n\n:card[{url}]");
    let refresh = || l.f.engine.refresh_cards("proj", "page.md", &content);
    assert!(refresh().await.unwrap());
    let titles = l.f.engine.card_titles("proj").await;
    assert_eq!(titles[&l.fake.url(PAGE)].title, "The Page");
    let raw: Vec<u8> = l.sql("SELECT payload_enc FROM confluence_cards").await;
    assert!(!raw.windows(8).any(|part| part == b"The Page"));
    let asked = l.fake.count("GET");
    assert!(!refresh().await.unwrap());
    assert_eq!(l.fake.count("GET"), asked);
    l.f.engine.auth().lock();
    assert!(l.f.engine.card_titles("proj").await.is_empty());
}

#[tokio::test]
async fn the_token_goes_only_to_the_site() {
    let l = Linked::new(TWO).await;
    l.import().await;
    let expected = format!("Basic {}", STANDARD.encode("me@example.com:token-1234"));
    let model = l.fake.model();
    assert!(!model.requests.is_empty());
    for request in &model.requests {
        assert_eq!(
            request.authorization.as_deref(),
            Some(expected.as_str()),
            "{}",
            request.path
        );
        assert!(!request.path.contains("token-1234"));
    }
}

#[tokio::test]
async fn a_rebuilt_database_keeps_the_link() {
    let l = drifted().await;
    let dir = l.f.path("proj");
    let backup = l.f.path("backup.db");
    l.execute("PRAGMA wal_checkpoint(TRUNCATE)").await;
    std::fs::copy(dir.join("knowledge.db"), &backup).unwrap();
    let new = tempfile::tempdir().unwrap();
    drop(crate::db::open_project_db(new.path()).unwrap());
    crate::discovery::copy_history(&backup, new.path()).unwrap();
    let conn = crate::db::open_project_db(new.path()).unwrap();
    let rows = store::pages(&conn).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].drifted && rows[0].latest_enc.is_some());
    let events: i64 = conn
        .query_row("SELECT COUNT(*) FROM confluence_events", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(events, 1);
}
