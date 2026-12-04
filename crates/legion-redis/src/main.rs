//! Legion's Redis / Valkey replication plugin (docs/REPLICATION.md, SPI v1):
//! `legion-replication-redis <operation>`, the request as JSON on standard
//! input, the response as JSON on standard output. Run by the agent in the
//! database container's jail, as its user, it speaks native RESP2 directly to
//! Redis or Valkey over TCP or a Unix socket and manages `REPLICAOF`,
//! `min-replicas-to-write`, `WAIT`, and `legion-replication.conf`.

mod redis;
mod resp;

use std::io::Read;
use std::process::ExitCode;

fn main() -> ExitCode {
    let operation = std::env::args().nth(1).unwrap_or_default();
    let result = if operation == "describe" {
        redis::handle(&operation, "", &mut redis::System)
    } else {
        let mut input = String::new();
        match std::io::stdin().read_to_string(&mut input) {
            Ok(_) => redis::handle(&operation, &input, &mut redis::System),
            Err(e) => Err(redis::Fail::new(format!("reading the request: {e}"))),
        }
    };
    match result {
        Ok(response) => {
            println!("{response}");
            ExitCode::SUCCESS
        }
        Err(f) => {
            eprintln!("{operation}: {}", f.message);
            let mut said = serde_json::json!({ "error": { "code": f.code, "message": f.message } });
            if let Some(p) = f.position {
                said["position"] = serde_json::to_value(p).expect("serialises");
            }
            println!("{said}");
            ExitCode::FAILURE
        }
    }
}
