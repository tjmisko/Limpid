use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::{files::find_executable, process::command};
use crate::library::{is_cpp, run};

/// The extension of a library built by [`compile`].
pub const EXTENSION: &str = "dll";

/// Build the C (`.c`) and C++ (`.cc`, `.cpp`) `sources` into one DLL at
/// `output`, with `include` on the header path. Uses the MSVC compiler of the
/// newest Visual Studio (Build Tools are enough), found the way Cargo's `cc`
/// finds it; without one, `clang` on `PATH`.
pub fn compile(sources: &[PathBuf], include: &Path, output: &Path) -> Result<(), String> {
    if let Some(cl) = find_msvc_tools::find(std::env::consts::ARCH, "cl.exe") {
        return compile_with_cl(cl, sources, include, output);
    }
    // clang++ for C++ sources: it also links the C++ runtime.
    let clang = if sources.iter().any(|source| is_cpp(source)) {
        "clang++"
    } else {
        "clang"
    };
    if let Some(clang) = on_path(clang) {
        return compile_with_clang(&clang, sources, include, output);
    }
    Err(
        "no C compiler found: install the Visual Studio Build Tools with \
         \"Desktop development with C++\", or LLVM's clang"
            .to_owned(),
    )
}

/// `cl` writes its objects, an import library and an export file next to the
/// DLL; all of them go to a folder of their own, which is removed after.
fn compile_with_cl(
    cl: Command,
    sources: &[PathBuf],
    include: &Path,
    output: &Path,
) -> Result<(), String> {
    let work = output.with_extension("build");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|error| format!("{}: {error}", work.display()))?;
    let built = work.join("grammar.dll");
    let mut cl = no_console(cl);
    cl.args(["/nologo", "/O2", "/LD", "/utf-8", "/EHsc", "/I"])
        .arg(include);
    for source in sources {
        // cl reads `.cpp` as C++ but not `.cc`; `/Tp` says so for one file.
        if is_cpp(source) {
            cl.arg("/Tp");
        }
        cl.arg(source);
    }
    // `/Fo` and `/Fe` take their value in the same argument.
    let mut objects = std::ffi::OsString::from("/Fo");
    objects.push(&work);
    objects.push("\\");
    let mut dll = std::ffi::OsString::from("/Fe");
    dll.push(&built);
    cl.arg(objects).arg(dll);
    let result = run(&mut cl).and_then(|()| {
        std::fs::rename(&built, output).map_err(|error| format!("{}: {error}", output.display()))
    });
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn compile_with_clang(
    clang: &Path,
    sources: &[PathBuf],
    include: &Path,
    output: &Path,
) -> Result<(), String> {
    let mut command = command(clang);
    command.args(["-O2", "-shared", "-I"]).arg(include);
    command.args(sources).arg("-o").arg(output);
    run(&mut command)
}

/// The same command, made with no console window, as every helper that
/// limpid-core starts is (see `process::command`).
fn no_console(mut cl: Command) -> Command {
    use std::os::windows::process::CommandExt as _;
    cl.creation_flags(super::process::CREATE_NO_WINDOW);
    cl
}

/// `name` as the shell would find it on `PATH`.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| find_executable(&dir.join(name)))
}
