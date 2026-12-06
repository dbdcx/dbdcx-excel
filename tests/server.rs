//! Serves the Excel files of the tests: prints its port and serves until stdin is closed.

mod workbooks;

use std::io::{BufRead, BufReader, Read, Write, stdin};
use std::net::{TcpListener, TcpStream};
use std::sync::LazyLock;
use std::thread;

/// Writing it takes some seconds, and a query downloads it twice
static TEXTS: LazyLock<Vec<u8>> = LazyLock::new(workbooks::texts);

fn serve(mut connection: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(connection.try_clone()?).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    // The rest of the head; the requests have no body
    while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
    let path = request.split(' ').nth(1).unwrap_or_default();
    let (status, body) = match path {
        "/orders.xlsx" => ("200 OK", workbooks::orders()),
        "/types.xlsx" => ("200 OK", workbooks::types()),
        "/numbers.xlsx" => ("200 OK", workbooks::numbers(100_000)),
        "/texts.xlsx" => ("200 OK", TEXTS.clone()),
        _ => ("404 Not Found", b"not found".to_vec()),
    };
    // The page of the tests has another origin
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    connection.write_all(head.as_bytes())?;
    connection.write_all(&body)
}

fn main() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("{}", listener.local_addr().unwrap().port());
    thread::spawn(move || {
        for connection in listener.incoming().flatten() {
            thread::spawn(move || {
                if let Err(error) = serve(connection) {
                    eprintln!("a connection failed: {error}");
                }
            });
        }
    });
    let _ = stdin().read_to_end(&mut vec![]);
}
