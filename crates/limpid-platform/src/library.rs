//! Building shared libraries from C and C++ sources at run time: the
//! Tree-sitter grammars limpid-core installs. `cc`/`c++` into a `.so` on
//! Unix; the MSVC compiler (or clang) into a `.dll` on Windows.

use std::{path::Path, process::Command};

pub use crate::os::library::{EXTENSION, compile};

/// Whether `source` is C++ by its extension.
pub(crate) fn is_cpp(source: &Path) -> bool {
    source
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["cc", "cpp", "cxx"]
                .iter()
                .any(|cpp| extension.eq_ignore_ascii_case(cpp))
        })
}

/// Run `command`; its stderr (or stdout: `cl` reports there) is the error.
pub(crate) fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .map_err(|error| format!("could not run {program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let said = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(format!("{program} failed ({}): {said}", output.status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A fresh folder whose name has a space and a non-ASCII letter.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("limpid library Zoë {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        dir
    }

    /// Whether this machine has the compiler `compile` would use; when not,
    /// the test says so and passes.
    fn compiler_present(sources: &[PathBuf], dir: &Path) -> bool {
        let probe = dir.join(format!("probe.{EXTENSION}"));
        match compile(sources, &dir.join("src"), &probe) {
            Err(error) if error.contains("could not run") || error.contains("no C compiler") => {
                eprintln!("skipped: no C compiler here ({error})");
                false
            }
            _ => {
                let _ = std::fs::remove_file(probe);
                true
            }
        }
    }

    #[test]
    fn should_know_cpp_sources_by_their_extension() {
        assert!(is_cpp(Path::new("src/scanner.cc")));
        assert!(is_cpp(Path::new(r"C:\a b\scanner.CPP")));
        assert!(is_cpp(Path::new("scanner.cxx")));
        assert!(!is_cpp(Path::new("src/parser.c")));
        assert!(!is_cpp(Path::new("cc")));
        assert!(!is_cpp(Path::new("")));
    }

    #[test]
    fn should_build_a_library_when_the_sources_are_c_in_a_folder_with_spaces() {
        let dir = scratch("c");
        std::fs::write(dir.join("src/answer.h"), "#define ANSWER 42\n").unwrap();
        let parser = dir.join("src/parser.c");
        std::fs::write(
            &parser,
            "#include \"answer.h\"\n\
             #ifdef _WIN32\n__declspec(dllexport)\n#endif\n\
             int limpid_answer(void) { return ANSWER; }\n",
        )
        .unwrap();
        let sources = [parser];
        if !compiler_present(&sources, &dir) {
            return;
        }
        let output = dir.join(format!("answer.{EXTENSION}"));
        compile(&sources, &dir.join("src"), &output).unwrap();
        assert!(std::fs::metadata(&output).unwrap().len() > 0);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "only src and the library remain: {left:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_build_a_library_when_one_source_is_cpp() {
        let dir = scratch("cpp");
        let parser = dir.join("src/parser.c");
        std::fs::write(&parser, "int limpid_parser(void) { return 1; }\n").unwrap();
        let scanner = dir.join("src/scanner.cc");
        std::fs::write(
            &scanner,
            "#include <vector>\n\
             extern \"C\" int limpid_scanner(void) { std::vector<int> v{1, 2}; return (int)v.size(); }\n",
        )
        .unwrap();
        let sources = [parser, scanner];
        if !compiler_present(&sources, &dir) {
            return;
        }
        let output = dir.join(format!("both.{EXTENSION}"));
        compile(&sources, &dir.join("src"), &output).unwrap();
        assert!(output.is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_report_the_compiler_error_when_a_source_does_not_compile() {
        let dir = scratch("broken");
        let parser = dir.join("src/parser.c");
        std::fs::write(&parser, "this is not C\n").unwrap();
        let sources = [parser];
        let output = dir.join(format!("broken.{EXTENSION}"));
        let Err(error) = compile(&sources, &dir.join("src"), &output) else {
            panic!("a broken source built");
        };
        if error.contains("could not run") || error.contains("no C compiler") {
            eprintln!("skipped: no C compiler here ({error})");
            return;
        }
        assert!(error.contains("failed"), "{error}");
        assert!(!output.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_fail_when_a_source_is_missing() {
        let dir = scratch("missing");
        let sources = [dir.join("src/absent.c")];
        let output = dir.join(format!("absent.{EXTENSION}"));
        assert!(compile(&sources, &dir.join("src"), &output).is_err());
        assert!(!output.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
