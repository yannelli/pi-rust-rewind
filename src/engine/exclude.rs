//! The built-in exclude list: what common tools create and can create again. It has the lowest
//! precedence, so a `!pattern` in an ignore file or `checkpoint.include` brings a path back.
//! Names that projects also use for sources, such as `build`, `dist`, `out`, and `vendor`, are
//! not here. Projects that generate them list them in `.gitignore`.

/// Installed by a package manager from a lock file.
const DEPENDENCIES: &[&str] = &[
    "node_modules/",
    "bower_components/",
    ".pnpm-store/",
    ".venv/",
    "venv/",
    ".bundle/",
    "Pods/",
    ".terraform/",
];

/// Written by compilers and bundlers under names that nothing else uses.
const BUILD_OUTPUT: &[&str] = &[
    "/target/",
    "__pycache__/",
    "*.py[co]",
    "*.egg-info/",
    ".next/",
    ".nuxt/",
    ".svelte-kit/",
    ".dart_tool/",
    ".stack-work/",
    "dist-newstyle/",
    "elm-stuff/",
    "DerivedData/",
];

/// Caches that tools fill again.
const CACHES: &[&str] = &[
    ".cache/",
    ".gradle/",
    ".mypy_cache/",
    ".parcel-cache/",
    ".pytest_cache/",
    ".ruff_cache/",
    ".tox/",
    ".nox/",
    ".turbo/",
    ".nyc_output/",
    ".ipynb_checkpoints/",
    ".sass-cache/",
];

/// Written by editors and operating systems next to the files of the project.
const LITTER: &[&str] = &[
    ".DS_Store",
    "._*",
    "Thumbs.db",
    "desktop.ini",
    "*.sw[op]",
    "*~",
    ".#*",
    "\\#*\\#",
];

pub fn patterns() -> impl Iterator<Item = &'static str> {
    [DEPENDENCIES, BUILD_OUTPUT, CACHES, LITTER]
        .into_iter()
        .flatten()
        .copied()
}
