use std::{
    io::Write,
    process::{Command, Stdio},
};
#[test]
fn blank_lines_recover_e2e() {
    let mut c = Command::new(env!("CARGO_BIN_EXE_docredock-worker"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut i = c.stdin.take().unwrap();
        writeln!(i, "\n{}\nnope", r#"{"id":"a","command":"ping"}"#).unwrap();
    }
    let o = c.wait_with_output().unwrap();
    let lines = String::from_utf8(o.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("\"id\":\"a\""));
    assert!(lines[1].contains("INVALID_JSON"));
}
