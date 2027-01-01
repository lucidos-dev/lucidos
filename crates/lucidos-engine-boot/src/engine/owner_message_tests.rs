use super::*;
use crate::engine::store_frontend::tests::Fixture;
use lucidos_source_store::ReviewCommit;

fn review(finding: Finding) -> Review {
    Review {
        main: "a".repeat(40),
        finding,
    }
}

#[test]
fn a_review_offers_the_exact_commit_it_lists() {
    let message = review_message(&review(Finding::Commits {
        total: 5,
        newest: vec![ReviewCommit {
            id: "a".repeat(40),
            author: "Test User".into(),
            subject: "fix: correct the drawer padding".into(),
        }],
    }));
    assert_eq!(message.kind, Some(BuildFailureKind::AwaitsReview));
    let listed = message.review.unwrap();
    assert_eq!((listed.commit, listed.total), ("a".repeat(40), 5));
    assert_eq!(
        listed.newest,
        ["fix: correct the drawer padding (Test User)"]
    );
}

#[test]
fn swapped_git_files_offer_nothing_to_trust() {
    let message = review_message(&review(Finding::Mismatch));
    assert_eq!(message.kind, Some(BuildFailureKind::SourceMismatch));
    assert_eq!(message.review, None);
}

#[tokio::test]
async fn only_a_relaunch_goes_back_past_the_running_engine() {
    let f = Fixture::new().await;
    let source = BuildSource::Store(f.frontend.store().clone());
    let back_to = |main: &String, total| Review {
        main: main.clone(),
        finding: Finding::Commits {
            total,
            newest: Vec::new(),
        },
    };
    let running = Some(f.engine_2.as_str());
    let older = back_to(&f.client_1, 0);
    assert!(goes_back(&older, running, &source).await);
    assert!(goes_back(&older, None, &source).await, "an unknown engine");
    let same_engine = goes_back(&back_to(&f.engine_2, 0), Some(&f.client_2), &source).await;
    assert!(!same_engine, "only the frontend went back");
    let not_switched_yet = Some(f.engine_1.as_str());
    let behind = goes_back(&back_to(&f.engine_2, 0), not_switched_yet, &source).await;
    assert!(!behind, "main is still newer than the running engine");
    assert!(!goes_back(&back_to(&f.client_1, 2), running, &source).await);
}
