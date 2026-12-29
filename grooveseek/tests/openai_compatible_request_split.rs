//! (kuriya 1325) `groove index` against an OpenAI-compatible endpoint that takes fewer inputs per
//! request than groove sends.
//!
//! Hugging Face Text Embeddings Inference takes 32 unless told otherwise, some hosted services 10,
//! 20 or 25, and each answers a longer list with 400, 413 or 422, which are also the answers to an
//! input that is too long on its own. What is checked here is what an operator sees: the file is
//! indexed whole, the run exits as it should, and the size that worked is used from then on. The
//! exact request sequences for more limits are pinned by the unit tests in
//! [`grooveseek::embedder`].
//!
//! Every test drives the real `groove` binary against [`crate::common::embed_mock`] through
//! [`crate::common::embed_cli`], so nothing is downloaded.

mod common;

use common::embed_cli::{
    BODY_SENTINEL, DIM, Fixture, REJECT_MARKER, fixture, open_reader, rejects_marker, reply,
    stderr_of,
};
use common::embed_mock::{
    DOC_MODEL, Framing, MockReply, Recorded, assert_dir_empty, default_response, embed_text,
};

use std::sync::atomic::{AtomicBool, Ordering};

/// The `[parsers]` section that has the `.txt` files of these tests read.
const TXT: &str = "\n[parsers]\nenabled = [\"md\", \"txt\"]\n";

const ALL_REJECTED: &str = "the embedding endpoint rejected every input this run tried to embed";

/// A paragraph long enough that no two share a piece (a piece holds at most 1,500 characters), in
/// words of its own: `name`, `index` and how often each word comes up tell it apart, so its
/// bag-of-words vector ([`embed_text`]) does too.
fn paragraph(name: &str, index: usize) -> String {
    let [a, b, c] = ["ash", "birch", "cedar"].map(|word| format!("{name}{word}{index}"));
    format!("{a} {b} {b} {c} {c} {c} ")
        .repeat(1 + 900 / (6 * (name.len() + 8)))
        .trim_end()
        .to_string()
}

/// A `.txt` of `pieces` paragraphs, each indexed as one piece. `bad` names the one that holds the
/// word [`rejects_marker`] refuses.
fn txt(name: &str, pieces: usize, bad: Option<usize>) -> String {
    let paragraphs: Vec<String> = (0..pieces)
        .map(|index| {
            let mut text = paragraph(name, index);
            if bad == Some(index) {
                text.push(' ');
                text.push_str(REJECT_MARKER);
            }
            text
        })
        .collect();
    paragraphs.join("\n\n") + "\n"
}

/// Refuse with `status` any request of more than `limit` inputs; answer the rest normally.
fn takes_at_most(
    limit: usize,
    status: u16,
) -> impl Fn(&Recorded) -> MockReply + Send + Sync + 'static {
    move |req| {
        if req.inputs().len() > limit {
            reply(status, &[])
        } else {
            MockReply::plain(default_response(req, DIM))
        }
    }
}

/// The number of inputs of each document-side request after the first `before`, in order.
fn sizes_since(fx: &Fixture, before: usize) -> Vec<usize> {
    fx.requests_since(before)
        .iter()
        .filter(|r| r.model() == Some(DOC_MODEL))
        .map(|r| r.inputs().len())
        .collect()
}

/// `rel` is indexed as `pieces` pieces, and each piece holds the vector of its own text.
///
/// Red if the vectors of a cut request come back in another order than its inputs: the pieces of
/// these tests all have different vectors.
fn assert_indexed_whole(fx: &Fixture, rel: &str, pieces: usize) {
    let stored = open_reader(fx)
        .stored_chunk_vectors_for_path(rel)
        .expect("read the stored vectors");
    assert_eq!(stored.len(), pieces, "{rel}");
    let expected: Vec<Vec<f32>> = stored
        .iter()
        .map(|chunk| embed_text(&chunk.content, DIM))
        .collect();
    for (index, chunk) in stored.iter().enumerate() {
        let vector: Vec<f32> = chunk
            .embedding
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        let near = |other: &[f32]| {
            vector.len() == other.len()
                && vector.iter().zip(other).all(|(x, y)| (x - y).abs() < 1e-5)
        };
        assert!(
            near(&expected[index]),
            "{rel}: piece {index} has the vector of another text"
        );
        assert!(
            expected
                .iter()
                .enumerate()
                .all(|(other, vector)| other == index || !near(vector)),
            "{rel}: piece {index} shares its vector with another, so the check above proves nothing"
        );
    }
}

/// The lines of `stderr` that say which request size the endpoint takes.
fn size_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.contains("per request from now on"))
        .collect()
}

/// An endpoint with the default limit of Text Embeddings Inference (32, answered with 422): a file
/// of 40 pieces and one of 100 are indexed whole, the run exits 0, and it says once what size it
/// settled on. The file after them starts at that size, and nothing is sent again by the next run.
///
/// Red if a refused request ends its file (the state before kuriya 1325: 40 and 100 pieces are
/// both refused and the run says it skipped them), or if the size is forgotten between files.
#[test]
fn index_takes_whole_files_from_an_endpoint_that_takes_32_inputs() {
    for (first, expected, size, refused) in [
        (100, vec![64, 1, 31, 32, 32, 4, 32, 8], 32, 64),
        (40, vec![40, 1, 19, 20, 20, 20], 20, 40),
    ] {
        let (a, b) = (txt("alder", first, None), txt("beech", 40, None));
        let fx = fixture(
            "groove-1325-limit-32",
            &[("a.txt", a.as_str()), ("b.txt", b.as_str())],
            TXT,
        );
        fx.answer_with(takes_at_most(32, 422));
        let out = fx.run_index();
        let stderr = stderr_of(&out);
        assert!(out.status.success(), "{stderr}");
        assert!(!stderr.contains("rejected"), "{stderr}");
        assert!(stderr.contains("2 updated"), "{stderr}");
        assert_eq!(sizes_since(&fx, 0), expected, "{stderr}");
        assert_eq!(
            size_lines(&stderr),
            [format!(
                "The embedding endpoint refused a request of {refused} inputs and accepted {size}; \
                 sending at most {size} per request from now on"
            )],
            "{stderr}"
        );
        assert!(!stderr.contains(BODY_SENTINEL), "{stderr}");
        assert!(out.stdout.is_empty(), "stdout is for results");
        assert_indexed_whole(&fx, "a.txt", first);
        assert_indexed_whole(&fx, "b.txt", 40);

        let before = fx.mock.requests().len();
        fx.index();
        assert!(sizes_since(&fx, before).is_empty(), "nothing changed");
        assert_dir_empty(&fx.cache);
    }
}

/// Limits that no halving of 64 lands on (25, 10) and the smallest there is: the files are still
/// indexed whole.
#[test]
fn index_takes_whole_files_whatever_the_limit_is() {
    for limit in [25, 10, 1] {
        let (a, b) = (txt("alder", 70, None), txt("beech", 12, None));
        let fx = fixture(
            &format!("groove-1325-limit-{limit}"),
            &[("a.txt", a.as_str()), ("b.txt", b.as_str())],
            TXT,
        );
        fx.answer_with(takes_at_most(limit, 400));
        let out = fx.run_index();
        let stderr = stderr_of(&out);
        assert!(out.status.success(), "limit {limit}: {stderr}");
        assert_eq!(size_lines(&stderr).len(), 1, "limit {limit}: {stderr}");
        assert_indexed_whole(&fx, "a.txt", 70);
        assert_indexed_whole(&fx, "b.txt", 12);
        assert_dir_empty(&fx.cache);
    }
}

/// `--quiet` takes away the per-file progress. The line on the size is a diagnostic of the
/// provider, like the one that names its models, and stays.
#[test]
fn index_quiet_still_says_which_size_it_settled_on() {
    let a = txt("alder", 40, None);
    let fx = fixture("groove-1325-quiet", &[("a.txt", a.as_str())], TXT);
    fx.answer_with(takes_at_most(32, 413));
    let out = fx
        .cmd()
        .args(["index", "--quiet", "--kb-path"])
        .arg(fx.kb())
        .output()
        .expect("spawn groove index --quiet");
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains("Using OpenAI-compatible embedding models:"),
        "{stderr}"
    );
    assert_eq!(size_lines(&stderr).len(), 1, "{stderr}");
    assert!(!stderr.contains("  a.txt"), "{stderr}");
    assert!(!stderr.contains("  indexed:"), "{stderr}");
    assert_dir_empty(&fx.cache);
}

/// One piece in the middle of a file is refused on its own account: the file is skipped with the
/// warning, nothing of it is written although half of it was accepted, and the run exits 0. The
/// file after it is still sent in one request, because that refusal said nothing about the size.
///
/// Red if the refused piece lowers the size, or if the accepted half is written.
#[test]
fn index_skips_a_file_with_one_refused_piece_and_keeps_its_request_size() {
    let (a, b) = (txt("alder", 40, Some(20)), txt("beech", 40, None));
    let fx = fixture(
        "groove-1325-bad-middle",
        &[("a.txt", a.as_str()), ("b.txt", b.as_str())],
        TXT,
    );
    fx.answer_with(rejects_marker(413));
    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "warning: a.txt: embedding endpoint rejected the input (HTTP 413); skipped, this file \
             is not in the index"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("1 updated") && stderr.contains("1 skipped"),
        "{stderr}"
    );
    assert_eq!(
        sizes_since(&fx, 0),
        [40, 1, 19, 20, 10, 5, 2, 1, 40],
        "{stderr}"
    );
    assert!(size_lines(&stderr).is_empty(), "{stderr}");
    assert!(!stderr.contains(BODY_SENTINEL), "{stderr}");
    assert_eq!((fx.documents(), fx.chunks()), (1, 40), "{stderr}");
    assert_indexed_whole(&fx, "b.txt", 40);
    assert_dir_empty(&fx.cache);
}

/// One file is all that changed, and one piece of it is refused. Where that piece is decides the
/// exit code: with pieces before it the endpoint accepted something, so the configuration works
/// and the run exits 0 with the warning; as the first piece nothing was accepted, and the run
/// fails as it did before requests were cut. Either way the index keeps the row it had.
#[test]
fn index_exit_code_follows_whether_anything_was_accepted_before_the_refused_piece() {
    for (bad, ok, sizes) in [
        (20, true, vec![40, 1, 19, 20, 10, 5, 2, 1]),
        (0, false, vec![40, 1]),
    ] {
        let old = txt("alder", 40, None);
        let fx = fixture(
            &format!("groove-1325-only-{bad}"),
            &[("a.txt", old.as_str())],
            TXT,
        );
        fx.index();

        fx.layout.write("a.txt", &txt("beech", 40, Some(bad)));
        fx.answer_with(rejects_marker(422));
        let before = fx.mock.requests().len();
        let out = fx.run_index();
        let stderr = stderr_of(&out);
        assert_eq!(out.status.success(), ok, "piece {bad}: {stderr}");
        assert_eq!(stderr.contains(ALL_REJECTED), !ok, "piece {bad}: {stderr}");
        assert!(
            stderr.contains(
                "warning: a.txt: embedding endpoint rejected the input (HTTP 422); skipped, the \
                 index keeps what it had for this file"
            ),
            "piece {bad}: {stderr}"
        );
        assert_eq!(sizes_since(&fx, before), sizes, "piece {bad}: {stderr}");
        assert_indexed_whole(&fx, "a.txt", 40);
        assert!(
            open_reader(&fx)
                .stored_chunk_vectors_for_path("a.txt")
                .expect("read the stored vectors")
                .iter()
                .all(|chunk| chunk.content.contains("alder")),
            "piece {bad}: the row must be the old one"
        );
        assert_dir_empty(&fx.cache);
    }
}

/// An endpoint that refuses everything, as one does that knows no such model: each file costs two
/// requests, the whole and its first piece, and the run fails with the message that points at the
/// configuration.
///
/// Red if a refused request is halved down to one input although nothing was ever accepted.
#[test]
fn index_sends_at_most_two_requests_per_file_while_everything_is_refused() {
    let files =
        ["alder", "beech", "cedar"].map(|name| (format!("{name}.txt"), txt(name, 40, None)));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(rel, body)| (rel.as_str(), body.as_str()))
        .collect();
    let fx = fixture("groove-1325-all", &files, TXT);
    fx.answer_with(|_| reply(400, &[]));
    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains(ALL_REJECTED), "{stderr}");
    assert!(stderr.contains("3 file(s)"), "{stderr}");
    assert_eq!(sizes_since(&fx, 0), [40, 1, 40, 1, 40, 1], "{stderr}");
    assert!(size_lines(&stderr).is_empty(), "{stderr}");
    assert_dir_empty(&fx.cache);
}

/// `--force` empties the index first, so one refused piece in the middle of a file still fails the
/// run, although other pieces of that file were accepted.
#[test]
fn index_force_still_fails_when_one_piece_is_refused() {
    let (a, b) = (txt("alder", 40, Some(20)), txt("beech", 40, None));
    let fx = fixture(
        "groove-1325-force",
        &[("a.txt", a.as_str()), ("b.txt", b.as_str())],
        TXT,
    );
    fx.answer_with(rejects_marker(413));
    let out = fx.index_force();
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("during a forced rebuild"), "{stderr}");
    assert!(!stderr.contains(ALL_REJECTED), "{stderr}");
    assert_eq!((fx.documents(), fx.chunks()), (1, 40), "{stderr}");
    assert_dir_empty(&fx.cache);
}

/// Each part of a cut request is retried on its own: a 503 answered to the second half has that
/// half sent again, and neither the whole nor the first half.
///
/// Red if the retries go around the cutting instead of inside it.
#[test]
fn index_retries_a_503_on_the_half_that_met_it() {
    let a = txt("alder", 64, None);
    let fx = fixture("groove-1325-503", &[("a.txt", a.as_str())], TXT);
    let failed = AtomicBool::new(false);
    fx.answer_with(move |req| match req.inputs().len() {
        33.. => reply(413, &[]),
        32 if !failed.swap(true, Ordering::SeqCst) => reply(503, &[("Retry-After", "0")]),
        _ => MockReply::plain(default_response(req, DIM)),
    });
    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(sizes_since(&fx, 0), [64, 1, 31, 32, 32], "{stderr}");
    let sent = fx.mock.requests();
    assert_eq!(sent[3].inputs(), sent[4].inputs(), "the same half again");
    assert_indexed_whole(&fx, "a.txt", 64);
    assert_dir_empty(&fx.cache);
}

/// A server too slow for a request of many inputs: the request is not cut (a timeout says nothing
/// about the inputs), the run stops as it did, and the error names the size of the request and the
/// setting to raise beside what it said before.
///
/// Red if the timeout is treated like a refusal (smaller requests follow), or if the sentence
/// does not reach the error the CLI prints.
#[test]
fn index_names_the_timeout_setting_when_a_request_of_many_inputs_times_out() {
    let a = txt("alder", 40, None);
    let fx = fixture(
        "groove-1325-timeout",
        &[("a.txt", a.as_str())],
        &format!("max_retries = 1\n{TXT}"),
    );
    // A one-second request timeout, so the stalled body fails fast.
    let config = std::fs::read_to_string(&fx.config).expect("read groove.toml");
    assert!(config.contains("timeout_seconds = 15\n"), "{config}");
    std::fs::write(
        &fx.config,
        config.replace("timeout_seconds = 15\n", "timeout_seconds = 1\n"),
    )
    .expect("write groove.toml");
    fx.answer_with(|req| MockReply {
        response: default_response(req, DIM),
        headers: Vec::new(),
        stall_body: true,
        truncate_body: false,
        framing: Framing::Exact,
    });
    let out = fx.run_index();
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "{stderr}");
    assert_eq!(sizes_since(&fx, 0), [40, 40], "{stderr}");
    assert!(
        stderr.contains("embedding endpoint still failing after 2 attempts (last: timed out)"),
        "{stderr}"
    );
    assert!(
        stderr.contains("40 inputs") && stderr.contains("[embedding] timeout_seconds"),
        "{stderr}"
    );
    assert_dir_empty(&fx.cache);
}

/// Only the last attempt decides whether the timeout setting is named. A request that timed out and
/// was then answered 503 until the retries ran out points at the server, not at the setting; one
/// answered 503 first and out of time at the end points at the setting.
///
/// Red if an earlier timeout is remembered, or if only the first attempt is looked at.
#[test]
fn index_names_the_timeout_setting_only_when_the_last_attempt_timed_out() {
    for (name, stalls_first, last) in [
        ("stall-503", true, "(last: HTTP 503)"),
        ("503-stall", false, "(last: timed out)"),
    ] {
        let a = txt("alder", 3, None);
        let fx = fixture(
            &format!("groove-1325-{name}"),
            &[("a.txt", a.as_str())],
            &format!("max_retries = 1\n{TXT}"),
        );
        // Short enough to wait for, long enough that the 503 always arrives in time.
        let config = std::fs::read_to_string(&fx.config).expect("read groove.toml");
        assert!(config.contains("timeout_seconds = 15\n"), "{config}");
        std::fs::write(
            &fx.config,
            config.replace("timeout_seconds = 15\n", "timeout_seconds = 3\n"),
        )
        .expect("write groove.toml");
        let first = AtomicBool::new(true);
        fx.answer_with(move |req| {
            if first.swap(false, Ordering::SeqCst) == stalls_first {
                MockReply {
                    response: default_response(req, DIM),
                    headers: Vec::new(),
                    stall_body: true,
                    truncate_body: false,
                    framing: Framing::Exact,
                }
            } else {
                reply(503, &[("Retry-After", "0")])
            }
        });
        let out = fx.run_index();
        let stderr = stderr_of(&out);
        assert!(!out.status.success(), "{name}: {stderr}");
        assert_eq!(sizes_since(&fx, 0), [3, 3], "{name}: {stderr}");
        assert!(stderr.contains(last), "{name}: {stderr}");
        assert_eq!(
            stderr.contains("[embedding] timeout_seconds"),
            !stalls_first,
            "{name}: {stderr}"
        );
        assert_dir_empty(&fx.cache);
    }
}
