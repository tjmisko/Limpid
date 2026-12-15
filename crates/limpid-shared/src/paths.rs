use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct Paths {
    pub home: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    pub data: Option<PathBuf>,
}

impl Paths {
    pub fn config_dir(&self) -> Option<PathBuf> {
        self.config.as_ref().map(|base| base.join("limpid"))
    }

    pub fn cache_dir(&self) -> Option<PathBuf> {
        self.cache.as_ref().map(|base| base.join("limpid"))
    }

    pub fn data_dir(&self) -> Option<PathBuf> {
        self.data.as_ref().map(|base| base.join("limpid"))
    }

    pub fn math_dir(&self) -> Option<PathBuf> {
        Some(self.cache_dir()?.join("math"))
    }
}

pub fn grammar_dir(root: &Path) -> PathBuf {
    root.join("grammars")
}
