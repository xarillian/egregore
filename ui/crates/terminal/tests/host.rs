mod support;

use terminal::{ClipboardWrites, Vt};

const CLIPBOARD_LIMIT: usize = 1024 * 1024;

use support::theme;

#[test]
fn resize_queues_a_report_only_when_the_program_requested_it() {
    let mut vt = Vt::new(20, 4, &theme());
    vt.resize(30, 5, 9, 18);
    assert!(vt.take_replies().is_empty(), "a shell receives no resize input");
    vt.write(b"\x1b[?2048h");
    assert_eq!(
        vt.take_replies(),
        b"\x1b[48;5;30;90;270t",
        "enabling reports current geometry before pixel mouse input"
    );
    vt.resize(40, 6, 9, 18);
    assert_eq!(vt.take_replies(), b"\x1b[48;6;40;108;360t");
    assert!(vt.take_replies().is_empty(), "the report is sent only once");
    vt.write(b"\x1b[?2048l");
    vt.resize(50, 7, 9, 18);
    assert!(vt.take_replies().is_empty());
}

#[test]
fn osc52_writes_are_decoded_and_bounded() {
    use base64::Engine;
    let mut vt = Vt::new(80, 24, &theme());
    vt.write(b"\x1b]52;c;aGVs");
    assert_eq!(vt.take_clipboard(), [None, None]);
    vt.write(b"bG8=\x07");
    assert_eq!(vt.take_clipboard(), [Some("hello".into()), None]);
    vt.write(b"\x1b]52;c;8J+YgA==\x1b\\");
    assert_eq!(vt.take_clipboard(), [Some("😀".into()), None]);
    for selector in b"01234567" {
        vt.write(format!("\x1b]52;{};aGk=\x07", *selector as char).as_bytes());
        assert_eq!(vt.take_clipboard(), [Some("hi".into()), None]);
    }
    vt.write(b"\x1b]52;p;aGk=\x07");
    let expected = if cfg!(target_os = "linux") { Some("hi".into()) } else { None };
    assert_eq!(vt.take_clipboard(), [None, expected]);
    for sequence in [b"\x1b]52;c;?\x07".as_slice(), b"\x1b]52;c;%%%\x07", b"\x1b]52;c;/w==\x07", b"\x1b]52;s;aGk=\x07"]
    {
        vt.write(sequence);
        assert_eq!(vt.take_clipboard(), [None, None]);
        assert!(vt.take_replies().is_empty());
    }
    let limit = base64::engine::general_purpose::STANDARD.encode(vec![b'x'; CLIPBOARD_LIMIT]);
    vt.write(format!("\x1b]52;c;{limit}\x07").as_bytes());
    assert_eq!(vt.take_clipboard()[0].as_ref().map(String::len), Some(CLIPBOARD_LIMIT));
    let huge = base64::engine::general_purpose::STANDARD.encode(vec![b'x'; CLIPBOARD_LIMIT + 1]);
    vt.write(format!("\x1b]52;c;{huge}\x07").as_bytes());
    assert_eq!(vt.take_clipboard(), [None, None]);
    vt.write(b"\x1b]52;c;b2s=\x07");
    assert_eq!(vt.take_clipboard(), [Some("ok".into()), None]);
    vt.set_clipboard_writes(ClipboardWrites::Refused);
    vt.write(b"\x1b]52;c;aGk=\x07");
    assert_eq!(vt.take_clipboard(), [None, None]);
    vt.set_clipboard_writes(ClipboardWrites::Allowed);
    vt.write(b"\x1b]52;c;YQ==\x07\x1b]52;c;Yg==\x07");
    assert_eq!(vt.take_clipboard(), [Some("b".into()), None]);
    vt.write(b"\x1b]52;c;YQ==\x07\x1b]52;c;\x07");
    assert_eq!(vt.take_clipboard(), [Some(String::new()), None]);
    vt.write(b"\x1b]52;p;\x1b\\");
    let expected = if cfg!(target_os = "linux") { Some(String::new()) } else { None };
    assert_eq!(vt.take_clipboard(), [None, expected]);
}

#[test]
fn title_is_reported_once() {
    let mut vt = Vt::new(20, 3, &theme());
    vt.write(b"\x1b]2;hello\x07");
    assert_eq!(vt.take_title().as_deref(), Some("hello"));
    assert_eq!(vt.take_title(), None);
}
