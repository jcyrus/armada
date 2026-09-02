//! The keyframe/delta codec round-trip.
//!
//! This is the load-bearing assumption for everything downstream: M1's event
//! bus ships these frames, M3's attach reconstructs a screen from them, and the
//! entire M5 PWA renders nothing else. If a client that applies a keyframe
//! followed by N deltas does not end up with the same screen the daemon has,
//! every one of those milestones is built on sand.
//!
//! The "client" here is a bare `vt100::Parser`, which is exactly what a real
//! client is: something that consumes ANSI and maintains a grid.

use armada_pty::{Geometry, Grid};

const COLS: u16 = 60;
const ROWS: u16 = 12;
const SCROLLBACK: usize = 100;

fn geometry() -> Geometry {
    Geometry::new(COLS, ROWS)
}

fn client() -> vt100::Parser {
    vt100::Parser::new(ROWS, COLS, SCROLLBACK)
}

fn server() -> Grid {
    Grid::with_scrollback(geometry(), SCROLLBACK)
}

/// Chunks chosen to exercise the parts of a terminal that a naive codec drops:
/// colours, absolute addressing, erases, wide characters, wrapping, cursor
/// visibility, the alternate buffer, and input modes.
fn corpus() -> Vec<&'static [u8]> {
    vec![
        b"plain text, then a newline\r\n",
        b"\x1b[1;31mbold red\x1b[0m normal\r\n",
        b"\x1b[38;5;208m256-colour\x1b[0m \x1b[48;2;10;20;30mtruecolour bg\x1b[0m\r\n",
        b"\x1b[5;20Habsolute cursor position",
        b"\x1b[2Kerased line\r\n",
        "unicode: \u{4f60}\u{597d} \u{1f680} caf\u{e9}\r\n".as_bytes(),
        b"wrapping: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n",
        b"\x1b[?25l", // hide cursor
        b"\x1b[4munderline\x1b[24m \x1b[7minverse\x1b[27m\r\n",
        b"\x1b[?2004h", // bracketed paste on: an input mode, not screen content
        b"\x1b[?1049h", // enter alternate screen
        b"\x1b[2J\x1b[H alt screen content \r\n",
        b"\x1b[3;10Hmore alt content",
        b"\x1b[?1049l", // back to the primary screen
        b"\x1b[?25h",   // show cursor
        b"final line after returning\r\n",
    ]
}

/// Both sides must agree byte-for-byte on how to render themselves.
fn assert_converged(server: &Grid, client: &vt100::Parser, at: &str) {
    let s = server.snapshot();
    let c = client.screen().state_formatted();
    assert_eq!(
        String::from_utf8_lossy(&c),
        String::from_utf8_lossy(&s),
        "client and server diverged {at}"
    );
    assert_eq!(
        client.screen().cursor_position(),
        server.cursor_position(),
        "cursor position diverged {at}"
    );
    assert_eq!(
        client.screen().alternate_screen(),
        server.alt_screen(),
        "alt-screen state diverged {at}"
    );
}

#[test]
fn a_keyframe_alone_reconstructs_the_screen() {
    let mut server = server();
    for chunk in corpus() {
        server.process(chunk);
    }

    // A client that has seen nothing at all applies one keyframe and is caught
    // up. This is the cold-attach path.
    let mut client = client();
    let kf = server.keyframe();
    assert!(kf.is_self_contained());
    client.process(&kf.payload);

    assert_converged(&server, &client, "after a single keyframe");
}

#[test]
fn a_keyframe_then_deltas_tracks_the_screen() {
    let mut server = server();
    let mut client = client();

    // Cold start: first frame is a keyframe by construction.
    server.process(b"initial\r\n");
    let first = server.next_frame().expect("first frame");
    assert!(first.is_self_contained());
    client.process(&first.payload);
    assert_converged(&server, &client, "after the initial keyframe");

    // Then every subsequent chunk travels as a delta, except across an
    // alternate-screen transition, which a delta cannot express.
    let mut prev_alt = server.alt_screen();
    for (i, chunk) in corpus().into_iter().enumerate() {
        server.process(chunk);
        let crossed_buffers = server.alt_screen() != prev_alt;
        if let Some(frame) = server.next_frame() {
            assert_eq!(
                frame.is_self_contained(),
                crossed_buffers,
                "frame {i}: expected {} here",
                if crossed_buffers {
                    "a keyframe"
                } else {
                    "a delta"
                }
            );
            client.process(&frame.payload);
        }
        prev_alt = server.alt_screen();
        assert_converged(&server, &client, &format!("after chunk {i}"));
    }
}

#[test]
fn a_keyframe_taken_in_the_alternate_screen_is_self_contained() {
    // vt100 encodes the alternate-screen mode in neither state_formatted nor
    // state_diff. Without an explicit selection prefix a client applying this
    // keyframe would land in the primary buffer and paint the alt-screen app's
    // output over the user's shell history.
    let mut server = server();
    server.process(b"primary buffer shell history\r\n");
    server.process(b"\x1b[?1049h");
    server.process(b"\x1b[2J\x1b[HALT SCREEN APP");
    assert!(server.alt_screen());

    let mut client = client();
    let kf = server.keyframe();
    client.process(&kf.payload);

    assert!(
        client.screen().alternate_screen(),
        "client must land in the alternate buffer, not the primary one"
    );
    assert_converged(&server, &client, "after an alt-screen keyframe");
}

#[test]
fn a_keyframe_returns_a_stale_client_to_the_primary_buffer() {
    // The mirror case: a client stuck in the alternate buffer must be pulled
    // back out by a keyframe from a server that is on the primary screen.
    let mut server = server();
    server.process(b"primary content\r\n");

    let mut client = client();
    client.process(b"\x1b[?1049h");
    client.process(b"stale alt content");
    assert!(client.screen().alternate_screen());

    let kf = server.keyframe();
    client.process(&kf.payload);

    assert!(
        !client.screen().alternate_screen(),
        "client should have been returned to the primary buffer"
    );
    assert_converged(&server, &client, "after a primary-buffer keyframe");
}

#[test]
fn alt_screen_transitions_force_a_keyframe() {
    let mut server = server();
    server.process(b"primary\r\n");
    server.next_frame().expect("initial keyframe");
    server.process(b"more primary\r\n");
    let d = server.next_frame().expect("delta");
    assert!(
        !d.is_self_contained(),
        "no transition yet, expected a delta"
    );

    server.process(b"\x1b[?1049h");
    let entering = server.next_frame().expect("frame on entering alt screen");
    assert!(
        entering.is_self_contained(),
        "entering the alternate screen must force a keyframe"
    );
    assert!(entering.alt_screen);

    server.process(b"\x1b[?1049l");
    let leaving = server.next_frame().expect("frame on leaving alt screen");
    assert!(
        leaving.is_self_contained(),
        "leaving the alternate screen must force a keyframe"
    );
    assert!(!leaving.alt_screen);
}

#[test]
fn frame_sequence_numbers_are_contiguous() {
    let mut server = server();
    let mut expected = 0u64;

    server.process(b"start");
    let f = server.next_frame().expect("frame");
    expected += 1;
    assert_eq!(f.seq, expected);

    for chunk in corpus() {
        server.process(chunk);
        if let Some(f) = server.next_frame() {
            expected += 1;
            assert_eq!(f.seq, expected, "sequence numbers must not skip");
        }
    }
}

#[test]
fn a_client_that_misses_deltas_recovers_from_a_keyframe() {
    // The resync path M1 depends on: a lagging client is not sent the deltas it
    // missed, it is sent one fresh keyframe and continues from there.
    let mut server = server();
    let mut client = client();

    server.process(b"before the gap\r\n");
    let f = server.next_frame().expect("frame");
    client.process(&f.payload);
    assert_converged(&server, &client, "before the gap");

    // Server advances; client receives none of it.
    for chunk in corpus() {
        server.process(chunk);
        let _dropped = server.next_frame();
    }
    let s = server.snapshot();
    let c = client.screen().state_formatted();
    assert_ne!(
        s, c,
        "the test needs the client to have actually fallen behind"
    );

    // One keyframe repairs everything.
    let kf = server.keyframe();
    client.process(&kf.payload);
    assert_converged(&server, &client, "after resync");
}

#[test]
fn deltas_resume_correctly_after_a_resync() {
    let mut server = server();
    let mut client = client();

    server.process(b"one\r\n");
    let f = server.next_frame().expect("frame");
    client.process(&f.payload);

    // Simulate a gap, then resync.
    server.process(b"two\r\n");
    let _dropped = server.next_frame();
    let kf = server.keyframe();
    client.process(&kf.payload);
    assert_converged(&server, &client, "after resync");

    // The delta baseline must now be the keyframe, not the stale pre-gap screen.
    server.process(b"three\r\n");
    let d = server.next_frame().expect("delta after resync");
    assert!(!d.is_self_contained());
    client.process(&d.payload);
    assert_converged(&server, &client, "after resuming deltas");
}

#[test]
fn a_resize_produces_a_usable_keyframe() {
    let mut server = server();
    server.process(b"content before resize\r\n");
    let f = server.next_frame().expect("frame");

    let mut client = client();
    client.process(&f.payload);
    assert_converged(&server, &client, "before resize");

    // Geometry is daemon-authoritative, so the client is re-sized to match and
    // then repaired with the keyframe the resize forces.
    let new_geom = Geometry::new(100, 30);
    server.resize(new_geom);
    server.process(b"content after resize\r\n");

    let mut client = vt100::Parser::new(new_geom.rows, new_geom.cols, SCROLLBACK);
    let frame = server.next_frame().expect("frame after resize");
    assert!(frame.is_self_contained(), "a resize must force a keyframe");
    client.process(&frame.payload);

    assert_converged(&server, &client, "after resize");
}

#[test]
fn binary_garbage_does_not_break_convergence() {
    // Agents emit malformed sequences, truncated escapes, and raw binary when
    // something goes wrong. The codec must still keep both sides in agreement.
    let mut server = server();
    let mut client = client();

    let junk: Vec<&[u8]> = vec![
        b"\x1b[",           // truncated CSI
        b"\x1b[999999999H", // absurd parameter
        b"\x00\x01\x02\x7f",
        b"\xff\xfe\xfd",      // invalid UTF-8
        b"\x1b]0;title\x07",  // OSC
        b"\x1bP+q544e\x1b\\", // DCS
        b"normal text again\r\n",
    ];

    server.process(b"start\r\n");
    let f = server.next_frame().expect("frame");
    client.process(&f.payload);

    for (i, chunk) in junk.into_iter().enumerate() {
        server.process(chunk);
        if let Some(frame) = server.next_frame() {
            client.process(&frame.payload);
        }
        assert_converged(&server, &client, &format!("after junk chunk {i}"));
    }
}

#[test]
fn chunk_boundaries_inside_escape_sequences_are_handled() {
    // PTY reads split wherever the kernel decides, which is routinely in the
    // middle of an escape sequence. Feeding the same bytes one at a time must
    // produce the same screen as feeding them in one go.
    let whole = b"\x1b[1;32mgreen\x1b[0m \x1b[4;10Hpositioned \x1b[38;5;99mcolour\x1b[0m";

    let mut all_at_once = server();
    all_at_once.process(whole);

    let mut byte_at_a_time = server();
    for b in whole {
        byte_at_a_time.process(&[*b]);
    }

    assert_eq!(
        String::from_utf8_lossy(&byte_at_a_time.snapshot()),
        String::from_utf8_lossy(&all_at_once.snapshot()),
        "escape sequences split across reads must parse identically"
    );
}
