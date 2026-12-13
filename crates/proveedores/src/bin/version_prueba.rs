//! Binario auxiliar para los tests de autodetección de agentes.
//!
//! Los tests lo copian a un directorio temporal con el nombre de un ejecutable
//! de agente. Su comportamiento depende del nombre con el que se invoca
//! (`current_exe`, sin extensión):
//! - contiene `marca`: antes de nada crea `ejecutado.txt` junto al ejecutable,
//!   para comprobar que la detección pasiva no lo ejecuta.
//! - contiene `lento`: con `--version`, duerme 30 s antes de responder.
//! - contiene `falla`: con `--version`, imprime `9.9.9` y sale con código 3.
//! - contiene `basura`: con `--version`, imprime un texto sin versión.
//! - en otro caso, con `--version` imprime `<nombre> 1.2.3 (prueba)`.
//!
//! Con cualquier otro argumento sale con código 2 sin imprimir por stdout.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("desconocido"));
    let nombre = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    if nombre.contains("marca")
        && let Some(dir) = exe.parent()
    {
        let _ = std::fs::write(dir.join("ejecutado.txt"), b"1");
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args != ["--version"] {
        eprintln!("argumentos inesperados: {args:?}");
        return ExitCode::from(2);
    }

    let mut salida = std::io::stdout().lock();
    if nombre.contains("lento") {
        std::thread::sleep(Duration::from_secs(30));
        let _ = writeln!(salida, "{nombre} 1.2.3");
        return ExitCode::SUCCESS;
    }
    if nombre.contains("falla") {
        let _ = writeln!(salida, "9.9.9");
        return ExitCode::from(3);
    }
    if nombre.contains("basura") {
        let _ = writeln!(salida, "sin numero de version");
        return ExitCode::SUCCESS;
    }
    let _ = writeln!(salida, "{nombre} 1.2.3 (prueba)");
    ExitCode::SUCCESS
}
