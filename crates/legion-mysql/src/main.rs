//! Legion's MySQL replication plugin (docs/REPLICATION.md, SPI v1):
//! `legion-replication-mysql <operation>`, the request as JSON on standard
//! input, the response as JSON on standard output. Run by the agent in the
//! database container's jail, as its user, it drives the image's own MySQL
//! tools (`mysqld`, `mysql`, `mysqladmin`, `mysqlbinlog`) with GTID
//! auto-positioning, the native MySQL `CLONE` plugin, and lossless
//! semi-synchronous replication (`AFTER_SYNC`).

mod gtid;
mod mysql;

use std::io::Read;
use std::process::ExitCode;

fn main() -> ExitCode {
    let operation = std::env::args().nth(1).unwrap_or_default();
    let result = if operation == "describe" {
        mysql::handle(&operation, "", &mut mysql::System)
    } else {
        let mut input = String::new();
        match std::io::stdin().read_to_string(&mut input) {
            Ok(_) => mysql::handle(&operation, &input, &mut mysql::System),
            Err(e) => Err(mysql::Fail::new(format!("reading the request: {e}"))),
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
