/// Node.js package manager variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodePm {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

/// Python framework variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PyFw {
    Django,
    FastAPI,
    Generic,
}

/// Project type detected from the working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectType {
    Flutter,
    Android,
    Ios,
    Node { manager: NodePm },
    Rust,
    Go,
    Ruby { rails: bool },
    Python { framework: Option<PyFw> },
    Unknown,
}
