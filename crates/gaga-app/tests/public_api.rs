use std::error::Error as _;
use std::io;

use gaga_app::{CancellationToken, ErrorKind, OperationContext, Progress};
use gaga_core::{Error, Footer, ObjectKind, ReadOptions};

#[test]
fn application_preserves_format_errors_and_their_causes() {
    let options = ReadOptions { max_root_bytes: 63 };
    let index = include_bytes!("../../../tests/vectors/empty.ggi");
    let result: gaga_app::Result<Footer> =
        Footer::read(&index[..], ObjectKind::ExternalIndex, options);
    assert_eq!(result.unwrap_err().kind(), ErrorKind::ResourceLimit);

    let cause = io::Error::other("example.invalid/?signature=secret");
    let error: gaga_app::Error =
        Error::new(ErrorKind::Unavailable, "read index").with_source(cause);
    assert_eq!(error.operation(), "read index");
    assert!(error.source().unwrap().is::<io::Error>());
    assert!(!format!("{error} {error:?}").contains("secret"));
}

#[test]
fn host_can_cancel_from_a_progress_callback() {
    let token = CancellationToken::default();
    let handle = token.clone();
    let mut received = Vec::new();
    let mut context = OperationContext {
        cancellation: token,
        on_progress: &mut |event| {
            received.push(event);
            handle.cancel();
        },
    };
    let event = Progress {
        completed_entries: 1,
        input_bytes: 1 << 40,
        output_bytes: 42,
    };
    assert_eq!(
        context.report(event).unwrap_err().kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(
        context.report(event).unwrap_err().kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(received, [event]);
}
