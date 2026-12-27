//! The `submilli:git` package declaration: repository constructors and methods.

use std::collections::BTreeMap;

use crate::{
    DefaultValue, FieldSig, FileId, MethodSig, ObjectField, PackageDeclaration, Param, Span, Type,
    TypeKind, TypeSymbol, Visibility,
};

use super::MODULE_NAME;

pub fn package_declaration() -> PackageDeclaration {
    let mut defs = PackageDeclaration::with_package(MODULE_NAME);
    let mut statics = BTreeMap::new();
    insert_static(
        &mut statics,
        "open",
        vec![string("path")],
        repository_type(),
        "/** Open an ordinary repository under the VFS root. A denial does not reveal whether the repository exists. Later calls check the current caller again.\n * @capability git.open { path }\n */",
    );
    insert_static(
        &mut statics,
        "init",
        vec![string("path"), options(&[("branch", Type::String)])],
        repository_type(),
        "/** Initialize a repository, default branch main. Requires blueprint Git identity.\n * @capability git.init { path }\n */",
    );
    insert_static(
        &mut statics,
        "clone",
        vec![
            string("url"),
            string("path"),
            options(&[
                ("branch", Type::String),
                ("depth", Type::Number),
                ("full", Type::Boolean),
                ("singleBranch", Type::Boolean),
            ]),
        ],
        repository_type(),
        "/** Shallow single-branch clone of an HTTPS repository (default depth 50, singleBranch true) into an empty VFS directory, following remote HEAD unless branch is specified. Pass { depth } to change depth, { singleBranch: false } to fetch all remote branches, or { full: true } for full history of all branches (branch implies singleBranch true). Requires only git.clone; authentication uses host-only GIT_TOKEN when needed.\n * @capability git.clone { path, remote: $url, remoteName: \"origin\", branch: string }\n */",
    );
    insert_repository_class(&mut defs, statics);
    defs
}

fn insert_static(
    statics: &mut BTreeMap<String, MethodSig>,
    name: &str,
    params: Vec<Param>,
    ret: Type,
    doc: &str,
) {
    statics.insert(
        name.into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params,
            ret,
            predicate: None,
            doc: crate::doc(FileId::GIT, doc),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
}

fn insert_repository_class(defs: &mut PackageDeclaration, statics: BTreeMap<String, MethodSig>) {
    let mut methods = BTreeMap::new();
    let entry = object(
        &[
            ("path", Type::String),
            ("staged", Type::String),
            ("unstaged", Type::String),
            ("untracked", Type::Boolean),
        ],
        false,
    );
    let commit = object(
        &[
            ("id", Type::String),
            ("message", Type::String),
            ("authorName", Type::String),
            ("authorEmail", Type::String),
        ],
        false,
    );
    methods.insert(
        "status".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![],
            ret: with_optional(
                object(
                    &[("entries", array(entry)), ("clean", Type::Boolean)],
                    false,
                ),
                "branch",
                Type::String,
            ),
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** Inspect staged, unstaged and untracked paths.\n * @capability git.read { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "log".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![options(&[
                ("limit", Type::Number),
                ("offset", Type::Number),
                ("path", Type::String),
                ("ref", Type::String),
            ])],
            ret: with_optional(
                object(&[("commits", array(commit))], false),
                "nextOffset",
                Type::Number,
            ),
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Read history, default 50 commits from HEAD; limit 1..1000, nonnegative integer offset; path keeps commits that changed that file and ref starts at that commit. Traversal is resource-bounded.\n * @capability git.read { path: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "diff".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![options(&[
                ("mode", Type::String),
                ("from", Type::String),
                ("to", Type::String),
            ])],
            ret: object(
                &[
                    ("patch", Type::String),
                    ("binaryPaths", array(Type::String)),
                ],
                false,
            ),
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Compare working (default), staged, or refs (requires from and to). Bounded patches and binary path markers.\n * @capability git.read { path: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "ls".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("ref"), default_string("path", "")],
            ret: array(object(
                &[("path", Type::String), ("kind", Type::String)],
                false,
            )),
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** List files and directories in a repository-relative directory at a commit. Omit path for the root. kind is file or directory; a file path can be passed to show. Working-tree and staged changes are not included.\n * @capability git.read { path: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "show".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("ref"), string("path")],
            ret: Type::Uint8Array,
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** Read file bytes from a commit.\n * @capability git.read { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "branches".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![],
            ret: array(object(
                &[
                    ("name", Type::String),
                    ("id", Type::String),
                    ("current", Type::Boolean),
                ],
                false,
            )),
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** List local branches.\n * @capability git.read { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "remotes".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![],
            ret: array(object(
                &[("name", Type::String), ("url", Type::String)],
                false,
            )),
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** List named remotes without credentials.\n * @capability git.read { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "add".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![Param::new("paths", crate::stdlib::read_only_array(Type::String))],
            ret: Type::Void,
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Stage explicit files or directories, including deletions. Use . for the working tree.\n * @capability git.write { path: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "commit".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("message"), options(&[("allowEmpty", Type::Boolean)])],
            ret: Type::String,
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Commit staged changes with Blueprint identity and return the commit ID. With no staged changes it is refused unless allowEmpty is true.\n * @capability git.commit { path: string, branch: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "createBranch".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("name"), default_string("start", "HEAD")],
            ret: Type::Void,
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** Create a branch without overwriting an existing branch.\n * @capability git.write { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "switchBranch".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("name")],
            ret: Type::Void,
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** Switch local branches; requires a completely clean working tree.\n * @capability git.write { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "addRemote".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("name"), string("url")],
            ret: Type::Void,
            predicate: None,
            doc: crate::doc(
                FileId::GIT,
                "/** Add a named HTTPS remote, for example origin or upstream.\n * @capability git.write { path: string }\n */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "setRemoteUrl".into(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![string("name"), string("url")],
            ret: Type::Void,
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Update an existing remote's HTTPS URL.\n * @capability git.write { path: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "fetch".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![
                default_string("remote", "origin"),
                default_string("branch", ""),
                options(&[("depth", Type::Number), ("full", Type::Boolean)]),
            ],
            ret: object(&[("branches", array(Type::String))], false),
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Fetch remote-tracking branches, defaulting to shallow depth 50 in an empty repository and preserving existing shallow or full history otherwise; pass { depth } or { full: false } for a shallow fetch, or { full: true } for full history / unshallowing. Empty branch requests every remote branch; every selected branch must be authorized. GIT_TOKEN is optional for public repositories.\n * @capability git.fetch { path: string, remoteName: $remote, remote: string, branch: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "pull".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![
                default_string("remote", "origin"),
                default_string("branch", ""),
                options(&[("depth", Type::Number), ("full", Type::Boolean)]),
            ],
            ret: object(
                &[("previous", Type::String), ("current", Type::String)],
                false,
            ),
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Fetch and fast-forward the current branch under git.fetch, preserving existing shallow or full history by default; pass { depth } or { full: false } for a shallow fetch, or { full: true } for full history / unshallowing. Divergence and dirty worktrees are refused.\n * @capability git.fetch { path: string, remoteName: $remote, remote: string, branch: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    methods.insert(
        "push".into(),
        MethodSig { overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![
                default_string("remote", "origin"),
                default_string("branch", ""),
            ],
            ret: with_optional(
                object(
                    &[
                        ("branch", Type::String),
                        ("current", Type::String),
                        ("upToDate", Type::Boolean),
                    ],
                    false,
                ),
                "previous",
                Type::String,
            ),
            predicate: None,
            doc: crate::doc(FileId::GIT, "/** Push a local branch to an HTTPS remote under git.push. Empty branch pushes the current branch; detached HEAD and non-fast-forward updates are refused. Authentication uses host-only GIT_TOKEN when needed.\n * @capability git.push { path: string, remoteName: $remote, remote: string, branch: string }\n */"),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    );
    defs.types.insert(
        "Repository".into(),
        TypeSymbol {
            name: "Repository".into(),
            mangled_name: crate::mangle::package_symbol(MODULE_NAME, "Repository"),
            declaration_span: Span::at(FileId::GIT),
            kind: TypeKind::Class {
                abstract_class: false,
                generics: Default::default(),
                methods,
                fields: BTreeMap::from([("path".into(), FieldSig {
                    ty: Type::String, visibility: Visibility::Private, readonly: true,
                    optional: false, doc: None,
                    method: false,
                    over_prototype: false,
                    abstract_property: false,
                    private_name: false,
                    inherited_from: None,
                })]),
                narrowing_checks: BTreeMap::new(),
                method_visibility: BTreeMap::new(),
                accessors: vec![],
                constructor: vec![string("path")],
                constructor_visibility: crate::Visibility::Public,
                statics,
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                extends: None,
                implements: vec![],
                doc: crate::doc(
                    FileId::GIT,
                    "/** A repository under the VFS root. Construct or use Repository.open to open an existing repository; both check git.open for the current caller. Repository.init and Repository.clone create one. */",
                ),
            },
            type_only: false,
        },
    );
}

fn object(fields: &[(&str, Type)], optional: bool) -> Type {
    Type::Object {
        index: None,
        more_indexes: Vec::new(),
        fields: fields
            .iter()
            .map(|(name, ty)| {
                (
                    (*name).to_owned(),
                    if optional {
                        ObjectField::optional(ty.clone())
                    } else {
                        ObjectField::required(ty.clone())
                    },
                )
            })
            .collect(),
    }
}

/// `ty` with an optional member the host leaves out when it has no value.
fn with_optional(mut ty: Type, name: &str, field: Type) -> Type {
    if let Type::Object { fields, .. } = &mut ty {
        fields.insert(name.to_owned(), ObjectField::optional(field));
    }
    ty
}

fn array(ty: Type) -> Type {
    Type::Array(Box::new(ty))
}

fn string(name: &str) -> Param {
    Param::new(name, Type::String)
}

fn default_string(name: &str, value: &str) -> Param {
    Param::with_default(name, Type::String, DefaultValue::String(value.into()))
}

fn options(fields: &[(&str, Type)]) -> Param {
    Param::with_default(
        "options",
        Type::union(vec![object(fields, true), Type::Undefined]),
        DefaultValue::Undefined,
    )
}

fn repository_type() -> Type {
    Type::ClassRef {
        mangled: crate::mangle::package_symbol(MODULE_NAME, "Repository"),
        package: crate::Package(MODULE_NAME.into()),
        name: "Repository".into(),
        args: vec![],
    }
}
