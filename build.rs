//! Finds libjxl, the JPEG XL reference library, for `src/jxl.rs`.

fn main() {
    for library in ["libjxl", "libjxl_threads"] {
        if let Err(e) = pkg_config::Config::new()
            .atleast_version("0.7")
            .probe(library)
        {
            panic!(
                "{library} not found: install libjxl (Arch: libjxl, Debian/Ubuntu: libjxl-dev, \
                 Fedora: libjxl-devel, macOS: brew install jpeg-xl). {e}"
            );
        }
    }
}
