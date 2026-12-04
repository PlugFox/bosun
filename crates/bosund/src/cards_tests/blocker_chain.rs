//! Dependency traversal through the API on synthetic, identity-scoped boards.

use std::time::{Duration, Instant};

use bosun_api::{
    CARD_BLOCKER_CHAIN_DEPTH, CARD_BLOCKER_CHAIN_ROWS, CardBlockerChain, CardBlockerNode,
    CardBlockerRevisit::{Cycle, Repeated},
    CardBlockerStatus::{Archived, CrossRepository, Local, Missing},
    ReadyWaitReason,
};
use bosun_store::CardImage;

use super::{page::image, *};
use crate::blockers::ReadyPoll;

fn card(id: u64, dependencies: &[u64]) -> CardImage {
    let mut card = image(
        id,
        i64::try_from(id).unwrap(),
        "alpha",
        CardColumn::Ready,
        &format!("Synthetic card {id}"),
    );
    card.card.body = format!("```bosun\nverdict = 'true'\nblocked-by = {dependencies:?}\n```\n");
    card
}

async fn chain(world: &World, id: u64) -> CardBlockerChain {
    serde_json::from_value(
        world
            .ok(
                "card.blocker_chain",
                json!({"identity": "a", "repo": "alpha", "card": id}),
            )
            .await,
    )
    .unwrap()
}

fn count(nodes: &[CardBlockerNode]) -> usize {
    nodes.iter().map(|node| 1 + count(&node.blockers)).sum()
}

#[tokio::test]
async fn blocking_chain_distinguishes_cycles_from_shared_and_unavailable_cards() {
    let world = World::with_repos("", true, &[("alpha", "a"), ("beta", "b"), ("gamma", "a")]).await;
    let mut archived = card(5, &[100]);
    archived.card.column = CardColumn::Done;
    archived.card.archived_ms = Some(AT);
    let mut remote = card(8, &[200]);
    remote.card.repo = "gamma".into();
    store(&world)
        .writer()
        .write(
            [
                card(1, &[3, 2, 5, 7, 8]),
                card(2, &[4]),
                card(3, &[4]),
                card(4, &[1]),
                archived,
                remote,
            ]
            .into_iter()
            .map(Write::CardRestored)
            .collect(),
        )
        .await
        .unwrap();
    world.state.identities["b"]
        .store
        .writer()
        .write(vec![Write::CardRestored(image(
            7,
            7,
            "beta",
            CardColumn::Ready,
            "Other identity dependency",
        ))])
        .await
        .unwrap();
    let revision = store(&world)
        .reader()
        .ready_board_revision("alpha")
        .await
        .unwrap();
    world.state.blockers.set_ready(
        "alpha",
        Some(ReadyPoll {
            config: world.state.identities["a"].config_snapshot(),
            control_revision: world.state.control.revision(),
            board_revision: Some(revision),
            expires: Instant::now() + Duration::from_secs(60),
            candidate: None,
            dependencies: vec![1, 2, 3, 4],
        }),
    );

    let result = chain(&world, 1).await;
    let [first, second, archived, missing, remote] = result.blockers.as_slice() else {
        panic!("unexpected direct blockers: {:?}", result.blockers);
    };
    assert_eq!(
        result
            .blockers
            .iter()
            .map(|row| (row.card, row.status))
            .collect::<Vec<_>>(),
        [
            (3, Local),
            (2, Local),
            (5, Archived),
            (7, Missing),
            (8, CrossRepository)
        ]
    );
    let deeper = &first.blockers[0];
    assert_eq!(deeper.card, 4);
    let back_edge = &deeper.blockers[0];
    assert_eq!(back_edge.card, 1);
    assert_eq!(back_edge.revisit, Some(Cycle));
    assert_eq!(back_edge.blockers, []);
    assert_eq!(second.blockers[0].card, deeper.card);
    assert_eq!(second.blockers[0].revisit, Some(Repeated));
    assert_eq!(second.blockers[0].blockers, []);
    assert_eq!(
        first.target.as_ref().unwrap().wait,
        Some(ReadyWaitReason::Dependencies)
    );
    assert_eq!(archived.target.as_ref().unwrap().column, "Done");
    assert_eq!(archived.blockers, []);
    assert!(missing.target.is_none() && remote.target.is_none());
    assert_eq!(remote.blockers, []);
    assert!(!result.truncated);
    assert_eq!(result, chain(&world, 1).await);

    for params in [
        json!({"identity": "a", "repo": "gamma", "card": 1}),
        json!({"identity": "b", "card": 1}),
    ] {
        assert_eq!(
            world.call("card.blocker_chain", params).await.unwrap_err()["code"],
            code::NOT_FOUND
        );
    }
    world.close().await;
}

#[tokio::test]
async fn blocking_chain_caps_depth_and_total_rows() {
    let world = world().await;
    let depth = u64::from(CARD_BLOCKER_CHAIN_DEPTH);
    let fanout: Vec<_> = (200..).take(CARD_BLOCKER_CHAIN_ROWS + 5).collect();
    let mut writes: Vec<_> = (100..=100 + depth + 1)
        .map(|id| Write::CardRestored(card(id, &[id + 1])))
        .collect();
    writes.push(Write::CardRestored(card(1010, &[1011, 1012])));
    writes.push(Write::CardRestored(card(1011, &fanout)));
    store(&world).writer().write(writes).await.unwrap();

    let deep = chain(&world, 100).await;
    assert!(deep.truncated);
    let mut level = deep.blockers.as_slice();
    for expected in 101..=100 + depth {
        let [node] = level else {
            panic!("expected one dependency at each level");
        };
        assert_eq!(node.card, expected);
        level = &node.blockers;
    }
    assert_eq!(level, []);

    let wide = chain(&world, 1010).await;
    assert!(wide.truncated);
    assert_eq!(count(&wide.blockers), CARD_BLOCKER_CHAIN_ROWS);
    assert_eq!(wide.blockers[0].blockers[0].card, fanout[0]);
    assert_eq!(wide.blockers.len(), 1);
    world.close().await;
}
