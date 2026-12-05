//! Legion's MariaDB replication plugin (docs/REPLICATION.md, SPI v1):
//! `legion-replication-mariadb <operation>`, the request as JSON on standard
//! input, the response as JSON on standard output. Run by the agent in the
//! database container's jail, as its user, it drives MariaDB's own tools
//! (`mariadbd`, `mariadb`, `mariadb-install-db`, `mariadb-dump`,
//! `mariadb-binlog`) and native MariaDB replication (`domain-server-seq`
//! GTIDs, built-in `AFTER_SYNC` semi-synchronous replication, and
//! `mariadb-binlog` point-in-time replay).

mod gtid;
mod mariadb;

use std::io::Read;
use std::process::ExitCode;

fn main() -> ExitCode {
    let operation = std::env::args().nth(1).unwrap_or_default();
    let result = if operation == "describe" {
        mariadb::handle(&operation, "", &mut mariadb::System)
    } else {
        let mut input = String::new();
        match std::io::stdin().read_to_string(&mut input) {
            Ok(_) => mariadb::handle(&operation, &input, &mut mariadb::System),
            Err(e) => Err(mariadb::Fail::new(format!("reading the request: {e}"))),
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
