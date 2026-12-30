use std::future::{pending, ready};
use std::pin::pin;

use futures_util::FutureExt as _;
use tokio::sync::Barrier;
use tokio::sync::oneshot;

use super::ModelTurn;

#[tokio::test]
async fn pieces_run_side_by_side() {
    let turn = ModelTurn::default();
    let both = Barrier::new(2);

    // Neither gets past the barrier unless both are under way at once.
    let ran = tokio::join!(turn.for_a_piece(both.wait()), turn.for_a_piece(both.wait()),);

    assert!(
        matches!(ran, (Some(_), Some(_))),
        "both pieces ran to their end",
    );
}

#[tokio::test]
async fn a_test_cuts_the_pieces_under_way_and_goes_first() {
    let turn = ModelTurn::default();
    let mut first = pin!(turn.for_a_piece(pending::<()>()));
    let mut second = pin!(turn.for_a_piece(pending::<()>()));
    assert_eq!(
        (None, None),
        (
            first.as_mut().now_or_never(),
            second.as_mut().now_or_never()
        ),
        "both pieces are under way",
    );

    let (finish, finished) = oneshot::channel();
    let mut test = pin!(turn.for_a_test(finished));
    assert_eq!(None, test.as_mut().now_or_never(), "the Test waits");
    let mut later = pin!(turn.for_a_piece(ready("later")));
    assert_eq!(
        None,
        later.as_mut().now_or_never(),
        "a piece that comes later waits behind the Test",
    );
    assert_eq!(
        (None, None),
        (first.await, second.await),
        "the pieces under way are cut",
    );

    assert_eq!(None, test.as_mut().now_or_never(), "the Test runs");
    assert_eq!(None, later.as_mut().now_or_never(), "and runs alone");
    finish.send("tested").expect("the Test still listens");
    assert_eq!(Ok("tested"), test.await);
    assert_eq!(Some("later"), later.await);
}

#[tokio::test]
async fn a_piece_waits_while_a_test_runs() {
    let turn = ModelTurn::default();
    let (finish, finished) = oneshot::channel::<()>();
    let mut test = pin!(turn.for_a_test(finished));
    assert_eq!(None, test.as_mut().now_or_never(), "the Test runs");

    let mut piece = pin!(turn.for_a_piece(ready("said")));
    assert_eq!(None, piece.as_mut().now_or_never(), "the piece waits");
    finish.send(()).expect("the Test still listens");
    assert_eq!(Ok(()), test.await);

    assert_eq!(
        Some("said"),
        piece.await,
        "a Test that is over cuts no piece",
    );
}

#[tokio::test]
async fn a_test_given_up_lets_the_pieces_go_on() {
    let turn = ModelTurn::default();
    let (finish, finished) = oneshot::channel::<()>();
    let mut running = Box::pin(turn.for_a_test(finished));
    assert_eq!(None, running.as_mut().now_or_never(), "a Test runs");
    let mut given_up = Box::pin(turn.for_a_test(pending::<()>()));
    assert_eq!(None, given_up.as_mut().now_or_never(), "another waits");

    drop(given_up);
    finish.send(()).expect("the Test still listens");
    assert_eq!(Ok(()), running.await);

    let mut piece = pin!(turn.for_a_piece(async {
        tokio::task::yield_now().await;
        "said"
    }));
    assert_eq!(
        None,
        piece.as_mut().now_or_never(),
        "the piece is under way"
    );
    assert_eq!(Some("said"), piece.await, "nobody waits any more");
}

#[tokio::test]
async fn two_tests_go_one_after_the_other() {
    let turn = ModelTurn::default();
    let (finish, finished) = oneshot::channel();
    let mut first = pin!(turn.for_a_test(finished));
    assert_eq!(None, first.as_mut().now_or_never(), "the first Test runs");

    let mut second = pin!(turn.for_a_test(ready("second")));
    assert_eq!(None, second.as_mut().now_or_never(), "the second waits");
    finish.send("first").expect("the first Test still listens");

    assert_eq!(Ok("first"), first.await);
    assert_eq!("second", second.await);
}
