use typed_arena::Arena;

// Centralized arenas container used throughout the crate. Each field is pub(crate)
// so other modules can allocate values with lifetimes tied to the arena.
pub struct FindRsItemArenas {
    pub(crate) syn_file: Arena<syn::File>,
    pub(crate) syn_ident: Arena<syn::Ident>,
    pub(crate) path_buf: Arena<std::path::PathBuf>,
    pub(crate) path_vec: Arena<Vec<std::path::PathBuf>>,
}

impl Default for FindRsItemArenas {
    fn default() -> Self {
        Self::new()
    }
}

impl FindRsItemArenas {
    pub fn new() -> Self {
        FindRsItemArenas {
            syn_file: Arena::new(),
            syn_ident: Arena::new(),
            path_buf: Arena::new(),
            path_vec: Arena::new(),
        }
    }
}
