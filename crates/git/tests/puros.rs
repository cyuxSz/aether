//! Tests sin git: validación de nombres, parser de diff y argumentos de `gh pr create`.

use std::path::Path;

use aether_git::{
    ArchivoDiff, EstadoArchivo, GitError, LineaDiff, OpcionesPr, argumentos_pr, parsear_diff,
    validar_hilo, validar_rama,
};

// ---------- validación ----------

#[test]
fn validar_rama_acepta_nombres_normales() {
    for ok in [
        "main",
        "hilo/uno",
        "feature/x-1_2",
        "aether/hilo-42",
        "v1.2",
    ] {
        assert!(validar_rama(ok).is_ok(), "debería aceptar {ok:?}");
    }
}

#[test]
fn validar_rama_rechaza_nombres_peligrosos_o_invalidos() {
    for malo in [
        "", "-x", "--force", "a b", "a..b", "a~1", "a^", "a:b", "a?", "a*", "a[b", "a\\b", "a@{1}",
        "/a", "a/", "a//b", "a.", "a.lock", ".a", "a/.b", "@", "a\tb", "a\nb",
    ] {
        match validar_rama(malo) {
            Err(GitError::ArgumentoInvalido(_)) => {}
            otro => panic!("{malo:?} debería ser ArgumentoInvalido, fue {otro:?}"),
        }
    }
}

#[test]
fn validar_hilo_solo_permite_ascii_seguro() {
    for ok in ["h1", "hilo-uno", "abc_DEF.9"] {
        assert!(validar_hilo(ok).is_ok(), "debería aceptar {ok:?}");
    }
    for malo in ["", "-h", ".h", "a/b", "a b", "a..b", "ñ", "a:b"] {
        match validar_hilo(malo) {
            Err(GitError::ArgumentoInvalido(_)) => {}
            otro => panic!("{malo:?} debería ser ArgumentoInvalido, fue {otro:?}"),
        }
    }
    let largo = "a".repeat(65);
    assert!(matches!(
        validar_hilo(&largo),
        Err(GitError::ArgumentoInvalido(_))
    ));
}

// ---------- parser de diff ----------

const DIFF_FIJO: &str = "\
diff --git a/src/main.rs b/src/main.rs
index 83db48f..bf269f4 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,4 @@ fn main() {
 linea1
-linea2
+linea2 cambiada
+linea nueva
 linea3
@@ -10 +11 @@
-fin
+fin2
\\ No newline at end of file
diff --git a/nuevo.txt b/nuevo.txt
new file mode 100644
index 0000000..3b18e51
--- /dev/null
+++ b/nuevo.txt
@@ -0,0 +1,2 @@
+hola
+mundo
diff --git a/viejo.txt b/viejo.txt
deleted file mode 100644
index 3b18e51..0000000
--- a/viejo.txt
+++ /dev/null
@@ -1 +0,0 @@
-adios
diff --git a/docs/a.md b/docs/b.md
similarity index 90%
rename from docs/a.md
rename to docs/b.md
index 1111111..2222222 100644
--- a/docs/a.md
+++ b/docs/b.md
@@ -1,2 +1,2 @@
 titulo
-uno
+dos
diff --git a/img/logo.png b/img/logo.png
new file mode 100644
index 0000000..e69de29
Binary files /dev/null and b/img/logo.png differ
diff --git a/dir/viejo nombre.txt b/dir/con espacio.txt
similarity index 100%
rename from dir/viejo nombre.txt
rename to dir/con espacio.txt
diff --git a/datos.bin b/datos.bin
index 1234567..89abcde 100644
Binary files a/datos.bin and b/datos.bin differ
";

fn archivo<'a>(archivos: &'a [ArchivoDiff], ruta: &str) -> &'a ArchivoDiff {
    archivos
        .iter()
        .find(|a| a.ruta == Path::new(ruta))
        .unwrap_or_else(|| panic!("no está {ruta:?} en {archivos:#?}"))
}

#[test]
fn parsear_diff_vacio_da_lista_vacia() {
    assert!(parsear_diff("").is_empty());
}

#[test]
fn parsear_diff_cuenta_archivos_en_orden() {
    let archivos = parsear_diff(DIFF_FIJO);
    let rutas: Vec<&str> = archivos.iter().map(|a| a.ruta.to_str().unwrap()).collect();
    assert_eq!(
        rutas,
        [
            "src/main.rs",
            "nuevo.txt",
            "viejo.txt",
            "docs/b.md",
            "img/logo.png",
            "dir/con espacio.txt",
            "datos.bin",
        ]
    );
}

#[test]
fn parsear_diff_modificado_con_hunks_y_conteos() {
    let archivos = parsear_diff(DIFF_FIJO);
    let a = archivo(&archivos, "src/main.rs");
    assert_eq!(a.estado, EstadoArchivo::Modificado);
    assert_eq!(a.ruta_anterior, None);
    assert!(!a.binario);
    assert_eq!(a.anadidas, 3);
    assert_eq!(a.borradas, 2);
    assert_eq!(a.hunks.len(), 2);

    let h = &a.hunks[0];
    assert_eq!(
        (
            h.inicio_viejo,
            h.lineas_viejo,
            h.inicio_nuevo,
            h.lineas_nuevo
        ),
        (1, 3, 1, 4)
    );
    assert_eq!(h.seccion, "fn main() {");
    assert_eq!(
        h.lineas,
        vec![
            LineaDiff::Contexto("linea1".into()),
            LineaDiff::Borrada("linea2".into()),
            LineaDiff::Anadida("linea2 cambiada".into()),
            LineaDiff::Anadida("linea nueva".into()),
            LineaDiff::Contexto("linea3".into()),
        ]
    );

    // "@@ -10 +11 @@": sin conteo significa 1; "\ No newline" es un marcador, no una línea.
    let h2 = &a.hunks[1];
    assert_eq!(
        (
            h2.inicio_viejo,
            h2.lineas_viejo,
            h2.inicio_nuevo,
            h2.lineas_nuevo
        ),
        (10, 1, 11, 1)
    );
    assert_eq!(h2.seccion, "");
    assert_eq!(
        h2.lineas,
        vec![
            LineaDiff::Borrada("fin".into()),
            LineaDiff::Anadida("fin2".into()),
            LineaDiff::SinSaltoFinal,
        ]
    );
}

#[test]
fn parsear_diff_anadido_y_borrado() {
    let archivos = parsear_diff(DIFF_FIJO);

    let n = archivo(&archivos, "nuevo.txt");
    assert_eq!(n.estado, EstadoArchivo::Anadido);
    assert_eq!((n.anadidas, n.borradas), (2, 0));
    assert_eq!(
        (
            n.hunks[0].inicio_viejo,
            n.hunks[0].lineas_viejo,
            n.hunks[0].inicio_nuevo,
            n.hunks[0].lineas_nuevo
        ),
        (0, 0, 1, 2)
    );

    let v = archivo(&archivos, "viejo.txt");
    assert_eq!(v.estado, EstadoArchivo::Borrado);
    assert_eq!((v.anadidas, v.borradas), (0, 1));
    assert_eq!(v.hunks[0].lineas, vec![LineaDiff::Borrada("adios".into())]);
}

#[test]
fn parsear_diff_renombrados() {
    let archivos = parsear_diff(DIFF_FIJO);

    let r = archivo(&archivos, "docs/b.md");
    assert_eq!(r.estado, EstadoArchivo::Renombrado);
    assert_eq!(r.ruta_anterior.as_deref(), Some(Path::new("docs/a.md")));
    assert_eq!((r.anadidas, r.borradas), (1, 1));
    assert_eq!(r.hunks.len(), 1);

    // Renombrado puro (100 %), con espacios en la ruta y sin hunks.
    let p = archivo(&archivos, "dir/con espacio.txt");
    assert_eq!(p.estado, EstadoArchivo::Renombrado);
    assert_eq!(
        p.ruta_anterior.as_deref(),
        Some(Path::new("dir/viejo nombre.txt"))
    );
    assert!(p.hunks.is_empty());
    assert_eq!((p.anadidas, p.borradas), (0, 0));
}

#[test]
fn parsear_diff_binarios() {
    let archivos = parsear_diff(DIFF_FIJO);

    let img = archivo(&archivos, "img/logo.png");
    assert!(img.binario);
    assert_eq!(img.estado, EstadoArchivo::Anadido);
    assert!(img.hunks.is_empty());
    assert_eq!((img.anadidas, img.borradas), (0, 0));

    let bin = archivo(&archivos, "datos.bin");
    assert!(bin.binario);
    assert_eq!(bin.estado, EstadoArchivo::Modificado);
}

// ---------- argumentos de gh pr create ----------

fn opciones() -> OpcionesPr {
    OpcionesPr {
        titulo: "Titulo del PR".into(),
        cuerpo: "Cuerpo\ncon dos lineas".into(),
        base: "main".into(),
        rama: "hilo/uno".into(),
        borrador: false,
    }
}

#[test]
fn argumentos_pr_forma_exacta() {
    let args = argumentos_pr(&opciones()).expect("opciones válidas");
    assert_eq!(
        args,
        vec![
            "pr",
            "create",
            "--title=Titulo del PR",
            "--body=Cuerpo\ncon dos lineas",
            "--base=main",
            "--head=hilo/uno",
        ]
    );
}

#[test]
fn argumentos_pr_borrador_y_valores_con_guion() {
    let mut o = opciones();
    o.borrador = true;
    o.titulo = "-no es una opcion".into();
    o.cuerpo = String::new();
    let args = argumentos_pr(&o).expect("opciones válidas");
    assert_eq!(
        args,
        vec![
            "pr",
            "create",
            "--title=-no es una opcion",
            "--body=",
            "--base=main",
            "--head=hilo/uno",
            "--draft",
        ]
    );
}

#[test]
fn argumentos_pr_rechaza_entradas_invalidas() {
    let mut o = opciones();
    o.titulo = "   ".into();
    assert!(matches!(
        argumentos_pr(&o),
        Err(GitError::ArgumentoInvalido(_))
    ));

    let mut o = opciones();
    o.base = "-main".into();
    assert!(matches!(
        argumentos_pr(&o),
        Err(GitError::ArgumentoInvalido(_))
    ));

    let mut o = opciones();
    o.rama = "a..b".into();
    assert!(matches!(
        argumentos_pr(&o),
        Err(GitError::ArgumentoInvalido(_))
    ));
}

#[test]
fn validar_hilo_rechaza_terminacion_lock() {
    assert!(matches!(
        validar_hilo("h.lock"),
        Err(GitError::ArgumentoInvalido(_))
    ));
}

#[test]
fn parsear_diff_decodifica_rutas_entre_comillas() {
    // Rutas tal como las imprime git: escapes C y octales UTF-8 entre comillas.
    let texto = [
        r#"diff --git "a/con#ttab.txt" "b/con#ttab.txt""#,
        "new file mode 100644",
        r#"+++ "b/con#ttab.txt""#,
        "@@ -0,0 +1 @@",
        "+x",
        r#"diff --git "a/#303#261.txt" "b/#303#261.txt""#,
        "index 1..2 100644",
        r#"diff --git "a/viejo #"q#".txt" "b/nuevo##n.txt""#,
        "similarity index 100%",
        r#"rename from "viejo #"q#".txt""#,
        r#"rename to "nuevo##n.txt""#,
        "diff --git a/sin comillas.txt b/sin comillas.txt",
        "index 1..2 100644",
        "",
    ]
    .join("\n")
    .replace('#', "\\");
    let a = parsear_diff(&texto);
    assert_eq!(a.len(), 4);
    assert_eq!(a[0].ruta, Path::new("con\ttab.txt"));
    assert_eq!(a[1].ruta, Path::new("ñ.txt"));
    assert_eq!(a[2].ruta, Path::new("nuevo\\n.txt"));
    assert_eq!(
        a[2].ruta_anterior.as_deref(),
        Some(Path::new("viejo \"q\".txt"))
    );
    assert_eq!(a[3].ruta, Path::new("sin comillas.txt"));
}

#[test]
fn validar_hilo_rechaza_punto_final_y_lock_en_mayusculas() {
    for malo in ["h.", "h.LOCK", "h.Lock"] {
        assert!(
            matches!(validar_hilo(malo), Err(GitError::ArgumentoInvalido(_))),
            "{malo:?}"
        );
    }
}

#[test]
fn parsear_diff_conserva_el_marcador_sin_salto_final_en_su_posicion() {
    let texto = "\
diff --git a/f b/f
--- a/f
+++ b/f
@@ -1 +1 @@
-hola
+hola
\\ No newline at end of file
";
    let a = parsear_diff(texto);
    assert_eq!(
        a[0].hunks[0].lineas,
        vec![
            LineaDiff::Borrada("hola".into()),
            LineaDiff::Anadida("hola".into()),
            LineaDiff::SinSaltoFinal,
        ]
    );
    assert_eq!((a[0].anadidas, a[0].borradas), (1, 1));

    let al_reves = "\
diff --git a/f b/f
--- a/f
+++ b/f
@@ -1 +1 @@
-hola
\\ No newline at end of file
+hola
";
    let b = parsear_diff(al_reves);
    assert_eq!(
        b[0].hunks[0].lineas,
        vec![
            LineaDiff::Borrada("hola".into()),
            LineaDiff::SinSaltoFinal,
            LineaDiff::Anadida("hola".into()),
        ]
    );
}

#[cfg(unix)]
#[test]
fn parsear_diff_distingue_rutas_con_bytes_no_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let texto = [
        r#"diff --git "a/x#376" "b/x#376""#,
        "new file mode 100644",
        r#"diff --git "a/x#377" "b/x#377""#,
        "new file mode 100644",
        "",
    ]
    .join("\n")
    .replace('#', "\\");
    let a = parsear_diff(&texto);
    assert_eq!(a[0].ruta.as_os_str().as_bytes(), b"x\xfe");
    assert_eq!(a[1].ruta.as_os_str().as_bytes(), b"x\xff");
    assert_ne!(a[0].ruta, a[1].ruta);
}
