//! Binario auxiliar para los tests de `aether-procesos`. Solo usa `std`.
//!
//! Modos (primer argumento):
//! - `eco`: repite cada línea de stdin en stdout; sale con 0 al cerrar stdin.
//! - `mixto`: escribe `{"a":1}`, `hola no json`, `{"b":2}` y sale con 0.
//! - `stderr <n>`: escribe `n` bytes `x` y luego `FIN` en stderr; sale con 0.
//! - `salir <codigo>`: sale con ese código.
//! - `amable`: lee stdin hasta EOF, escribe `{"adios":true}` y sale con 0.
//! - `terco`: ignora stdin y duerme para siempre.
//! - `env <VAR>...`: escribe un objeto JSON con el valor de cada variable (o null).
//! - `cwd`: escribe `{"cwd":"<directorio actual>"}`.
//! - `latido <ruta>`: agrega un byte a `ruta` cada 50 ms, para siempre.
//! - `nieto <ruta> <terco|amable>`: lanza `latido <ruta>` como nieto, escribe
//!   `{"nieto":<pid>}` y luego se comporta como `terco` o `amable`.
//! - `larga <n>`: escribe `{"a":1}`, una línea de `n` bytes `x` y `{"b":2}`; sale con 0.
//! - `rafaga <ruta>`: escribe líneas de 100 bytes sin parar y agrega un byte a
//!   `ruta` por cada línea escrita (se detiene solo si el pipe se llena).
//! - `muchas <n>`: escribe `n` líneas de 100 bytes y sale con 0.
//! - `grande <n> <ruta>`: escribe líneas de `n` bytes sin parar y agrega un
//!   byte a `ruta` por cada línea completa (se detiene si el pipe se llena).
//! - `huerfano <ruta>`: lanza `latido <ruta>` como nieto y sale con 0 de inmediato.
//! - `reservar <mib>`: reserva y escribe un búfer privado de `<mib>` MiB, escribe
//!   `{"listo":true}` y espera EOF en stdin antes de salir con 0.

use std::io::{self, BufRead, Read, Write};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let modo = args.first().map(String::as_str).unwrap_or("");
    match modo {
        "eco" => eco(),
        "mixto" => {
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{{\"a\":1}}");
            let _ = writeln!(out, "hola no json");
            let _ = writeln!(out, "{{\"b\":2}}");
            let _ = out.flush();
        }
        "larga" => {
            let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{{\"a\":1}}");
            let _ = out.write_all(&vec![b'x'; n]);
            let _ = writeln!(out);
            let _ = writeln!(out, "{{\"b\":2}}");
            let _ = out.flush();
        }
        "rafaga" => {
            let ruta = args.get(1).expect("falta la ruta");
            let mut cuenta = std::fs::File::create(ruta).expect("crear conteo");
            let linea = format!(
                "{{\"r\":\"{}\"}}
",
                "x".repeat(90)
            );
            let mut out = io::stdout().lock();
            loop {
                if out.write_all(linea.as_bytes()).is_err() || out.flush().is_err() {
                    break;
                }
                let _ = cuenta.write_all(b".");
            }
        }
        "muchas" => {
            let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let linea = format!("{{\"m\":\"{}\"}}\n", "x".repeat(90));
            let mut out = io::stdout().lock();
            for _ in 0..n {
                if out.write_all(linea.as_bytes()).is_err() {
                    break;
                }
            }
            let _ = out.flush();
        }
        "grande" => {
            let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let ruta = args.get(2).expect("falta la ruta");
            let mut cuenta = std::fs::File::create(ruta).expect("crear conteo");
            let mut linea = vec![b'x'; n];
            linea.push(b'\n');
            let mut out = io::stdout().lock();
            loop {
                if out.write_all(&linea).is_err() || out.flush().is_err() {
                    break;
                }
                let _ = cuenta.write_all(b".");
            }
        }
        "stderr" => {
            let n: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let mut err = io::stderr().lock();
            let bloque = vec![b'x'; 4096];
            let mut restante = n;
            while restante > 0 {
                let k = restante.min(bloque.len());
                let _ = err.write_all(&bloque[..k]);
                restante -= k;
            }
            let _ = err.write_all(b"FIN");
            let _ = err.flush();
        }
        "salir" => {
            let codigo: i32 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            std::process::exit(codigo);
        }
        "amable" => amable(),
        "terco" => terco(),
        "env" => {
            let campos: Vec<String> = args[1..]
                .iter()
                .map(|nombre| {
                    let valor = match std::env::var(nombre) {
                        Ok(v) => format!("\"{}\"", escapar(&v)),
                        Err(_) => "null".to_string(),
                    };
                    format!("\"{}\":{}", escapar(nombre), valor)
                })
                .collect();
            println!("{{{}}}", campos.join(","));
        }
        "cwd" => {
            let dir = std::env::current_dir().expect("directorio actual");
            println!("{{\"cwd\":\"{}\"}}", escapar(&dir.to_string_lossy()));
        }
        "latido" => {
            let ruta = args.get(1).expect("falta la ruta");
            loop {
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(ruta)
                {
                    let _ = f.write_all(b".");
                }
                sleep(Duration::from_millis(50));
            }
        }
        "nieto" => {
            let ruta = args.get(1).expect("falta la ruta");
            let despues = args.get(2).map(String::as_str).unwrap_or("terco");
            // Deja tiempo a que el padre meta este proceso en su Job Object
            // antes de crear al nieto.
            sleep(Duration::from_millis(150));
            let yo = std::env::current_exe().expect("ruta del ejecutable");
            // A propósito no se espera al nieto: el test comprueba que el
            // runner lo mata junto con el árbol.
            #[allow(clippy::zombie_processes)]
            let nieto = Command::new(yo)
                .args(["latido", ruta])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("lanzar nieto");
            println!("{{\"nieto\":{}}}", nieto.id());
            let _ = io::stdout().flush();
            if despues == "amable" {
                amable();
            } else {
                terco();
            }
        }
        "huerfano" => {
            let ruta = args.get(1).expect("falta la ruta");
            let yo = std::env::current_exe().expect("ruta del ejecutable");
            #[allow(clippy::zombie_processes)]
            let _nieto = Command::new(yo)
                .args(["latido", ruta])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("lanzar nieto");
        }
        "reservar" => {
            let mib: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let mut bufer = vec![0u8; mib * 1024 * 1024];
            // Tocar cada página obliga al SO a comprometerla de verdad.
            for (i, b) in bufer.iter_mut().enumerate().step_by(4096) {
                *b = (i % 251) as u8 | 1;
            }
            let bufer = std::hint::black_box(bufer);
            println!("{{\"listo\":true}}");
            let _ = io::stdout().flush();
            let mut basura = Vec::new();
            let _ = io::stdin().read_to_end(&mut basura);
            std::hint::black_box(&bufer);
        }
        otro => {
            eprintln!("modo desconocido: {otro}");
            std::process::exit(2);
        }
    }
}

fn eco() {
    let stdin = io::stdin();
    let mut out = io::stdout().lock();
    for linea in stdin.lock().lines() {
        let Ok(linea) = linea else { break };
        let _ = writeln!(out, "{linea}");
        let _ = out.flush();
    }
}

fn amable() {
    let mut basura = Vec::new();
    let _ = io::stdin().read_to_end(&mut basura);
    println!("{{\"adios\":true}}");
    let _ = io::stdout().flush();
}

fn terco() -> ! {
    loop {
        sleep(Duration::from_secs(3600));
    }
}

fn escapar(s: &str) -> String {
    let mut r = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => r.push_str("\\\""),
            '\\' => r.push_str("\\\\"),
            '\n' => r.push_str("\\n"),
            '\r' => r.push_str("\\r"),
            '\t' => r.push_str("\\t"),
            c if (c as u32) < 0x20 => r.push_str(&format!("\\u{:04x}", c as u32)),
            c => r.push(c),
        }
    }
    r
}
