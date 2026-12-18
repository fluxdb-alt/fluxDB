use fluxdb_http_script::{ScriptInput, run_script};
use std::time::Instant;

fn main() {
    let mut input = ScriptInput::default();
    input.body = r#"{"name":"fluxdb","n":1}"#.to_string();
    input.variables.insert("csrfToken".into(), "abc123".into());
    let script = std::fs::read_to_string(std::env::args().nth(1).unwrap()).unwrap();
    for _ in 0..3 {
        let start = Instant::now();
        let out = run_script(&script, &input)
            .map_err(|error| error.message().to_string())
            .unwrap();
        println!(
            "{:?} body={} logs={}",
            start.elapsed(),
            out.body.len(),
            out.logs.len()
        );
    }
}
