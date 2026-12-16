use std::path::{Path, PathBuf};

use super::process::command;
use crate::library::{is_cpp, run};

/// The extension of a library built by [`compile`]. macOS keeps `.so` as
/// well: limpid loads its grammars by this name, not the system's.
pub const EXTENSION: &str = "so";

/// Build the C (`.c`) and C++ (`.cc`, `.cpp`) `sources` into one shared
/// library at `output`, with `include` on the header path. Uses `cc`, and
/// `c++` when a source is C++.
pub fn compile(sources: &[PathBuf], include: &Path, output: &Path) -> Result<(), String> {
    let has_cpp = sources.iter().any(|source| is_cpp(source));
    if !has_cpp {
        let mut cc = command("cc");
        cc.args(["-O2", "-fPIC", "-shared", "-I"]).arg(include);
        cc.args(sources).arg("-o").arg(output);
        return run(&mut cc);
    }
    // C and C++ cannot share one compiler call: build objects, link with c++.
    let mut objects = Vec::new();
    let result = (|| {
        for (index, source) in sources.iter().enumerate() {
            let object = output.with_extension(format!("{index}.o"));
            let compiler = if is_cpp(source) { "c++" } else { "cc" };
            objects.push(object.clone());
            run(command(compiler)
                .args(["-O2", "-fPIC", "-c", "-I"])
                .arg(include)
                .arg(source)
                .arg("-o")
                .arg(&object))?;
        }
        run(command("c++")
            .arg("-shared")
            .args(&objects)
            .arg("-o")
            .arg(output))
    })();
    for object in objects {
        let _ = std::fs::remove_file(object);
    }
    result
}
