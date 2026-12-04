//! Normalization and confirmation invariants independent of Telegram delivery.

use bosun_store::{Options, Store};

use super::*;

const OWNER: Owner = Owner {
    chat_id: 12,
    sender_id: 13,
};

#[test]
fn telegram_follow_draft_normalizes_lines_spacing_and_controls() {
    let proposal = Proposal::from_text(
        "\r\n\t  Review\u{00a0}  notes \u{202e}\r\n\r\n  First\tstep.\u{2028} Second\0 step.\r ",
    )
    .unwrap();
    assert_eq!(proposal.title, "Review notes");
    assert_eq!(proposal.body, "Review notes\n\nFirst step.\nSecond step.");
    assert!(Proposal::from_text("\r\n\t\u{2067}\0").is_none());
}

#[test]
fn telegram_follow_draft_bounds_the_title_without_cutting_unicode_or_the_body() {
    let idea = "\u{754c}".repeat(SUGGESTION_CAP);
    let proposal = Proposal::from_text(&idea).unwrap();
    assert_eq!(proposal.title, "\u{754c}".repeat(TITLE_CAP));
    assert_eq!(proposal.body, idea);
    assert!(valid_text(&proposal.title, TITLE_CAP, false));
    assert!(valid_text(&proposal.body, BODY_CAP, true));
}

#[tokio::test]
async fn telegram_follow_draft_refuses_changed_preview_content() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("draft.db"), Options::default())
        .await
        .unwrap();
    let mut drafts = Drafts::new(
        None,
        store.reader().clone(),
        store.writer().clone(),
        RepoSet::new(Vec::new(), BTreeMap::new()),
        false,
    );

    for change_title in [true, false] {
        drafts
            .answer(Request::Suggest("Original text"), OWNER)
            .await;
        let pending = drafts.pending.get_mut(&OWNER.sender_id).unwrap();
        let code = pending.code.clone();
        if change_title {
            pending.proposal.title = "Changed title".to_owned();
        } else {
            pending.proposal.body = "Changed body".to_owned();
        }
        assert_eq!(
            drafts.answer(Request::Confirm(&code), OWNER).await,
            REJECTED
        );
        assert_eq!(store.reader().cards(None, false).await.unwrap(), []);
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn telegram_follow_draft_confirmation_expires_and_is_bound_to_the_preview_owner() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("draft.db"), Options::default())
        .await
        .unwrap();
    let mut drafts = Drafts::new(
        None,
        store.reader().clone(),
        store.writer().clone(),
        RepoSet::new(Vec::new(), BTreeMap::new()),
        false,
    );
    drafts.answer(Request::Suggest("Draft a note"), OWNER).await;
    let pending = &drafts.pending[&OWNER.sender_id];
    let code = pending.code.clone();
    let expires = pending.expires;
    let now = expires - CONFIRM_TTL;
    let wrong_sender = Owner {
        sender_id: OWNER.sender_id + 1,
        ..OWNER
    };
    let wrong_chat = Owner {
        chat_id: OWNER.chat_id + 1,
        ..OWNER
    };
    assert_eq!(drafts.confirm(wrong_sender, &code, now).await, REJECTED);
    assert_eq!(drafts.confirm(wrong_chat, &code, now).await, REJECTED);
    assert_eq!(drafts.confirm(OWNER, &code, expires).await, REJECTED);
    assert_eq!(store.reader().cards(None, false).await.unwrap(), []);
    store.close().await.unwrap();
}
