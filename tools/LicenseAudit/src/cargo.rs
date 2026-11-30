use serde::Deserialize;
use spdx::Expression;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const TARGETS: [&str; 6] = [
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
];

const PRODUCTS: [Product; 2] = [
    Product {
        name: "CLI",
        manifest: "src/DocRedock.App/Cargo.toml",
        features: &["--features", "release-cli"],
    },
    Product {
        name: "desktop",
        manifest: "src/DocRedock.Desktop/Cargo.toml",
        features: &[],
    },
];

struct Product {
    name: &'static str,
    manifest: &'static str,
    features: &'static [&'static str],
}

pub(super) struct Audit {
    pub(super) dependencies: usize,
    pub(super) violations: Vec<String>,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    source: Option<String>,
    license: Option<String>,
    targets: Vec<PackageTarget>,
}

#[derive(Deserialize)]
struct PackageTarget {
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct Resolve {
    root: String,
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    deps: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    pkg: String,
    dep_kinds: Vec<DependencyKind>,
}

#[derive(Deserialize)]
struct DependencyKind {
    kind: Option<Kind>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Build,
    Dev,
    Normal,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Role {
    Runtime,
    CompileTime,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::CompileTime => "build/proc-macro",
        }
    }
}

pub(super) fn inputs(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    PRODUCTS.iter().flat_map(|product| {
        let manifest = root.join(product.manifest);
        [manifest.with_file_name("Cargo.lock"), manifest]
    })
}

pub(super) fn audit(root: &Path, allowed: &[String]) -> Result<Audit, Box<dyn std::error::Error>> {
    let internal_manifests = PRODUCTS
        .iter()
        .map(|product| fs::canonicalize(root.join(product.manifest)))
        .collect::<io::Result<HashSet<_>>>()?;
    let mut seen = HashSet::new();
    let mut findings = BTreeMap::<_, BTreeSet<_>>::new();
    for product in &PRODUCTS {
        for target in TARGETS {
            let mut command = metadata_command(root, product, target);
            let output = command.output()?;
            if !output.status.success() {
                return Err(format!(
                    "Cargo metadata failed for {} on {target}: {}",
                    product.name,
                    String::from_utf8_lossy(&output.stderr).trim()
                )
                .into());
            }
            let metadata: Metadata = serde_json::from_slice(&output.stdout).map_err(|error| {
                format!(
                    "Invalid Cargo metadata for {} on {target}: {error}",
                    product.name
                )
            })?;
            let packages = reachable_packages(&metadata)?;
            if fs::canonicalize(&packages[0].0.manifest_path)?
                != fs::canonicalize(root.join(product.manifest))?
            {
                return Err(format!(
                    "Cargo metadata returned the wrong root for {}",
                    product.name
                )
                .into());
            }
            for (package, role) in packages {
                if package.source.is_none()
                    && internal_manifests.contains(&fs::canonicalize(&package.manifest_path)?)
                {
                    continue;
                }
                seen.insert(package.id.clone());
                if let Some(problem) = license_problem(package.license.as_deref(), allowed) {
                    findings
                        .entry((package.name.clone(), package.version.clone(), problem))
                        .or_default()
                        .insert((product.name, target, role));
                }
            }
        }
    }
    let violations = findings
        .into_iter()
        .map(|((name, version, problem), profiles)| {
            let roles = profiles
                .iter()
                .map(|(_, _, role)| role.label())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            let affected = profiles
                .into_iter()
                .map(|(product, target, _)| format!("{product}/{target}"))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            format!("LIC008: Cargo package {name} {version} {problem}. Roles: {roles}. Affected: {affected}.")
        })
        .collect();
    Ok(Audit {
        dependencies: seen.len(),
        violations,
    })
}

fn metadata_command(root: &Path, product: &Product, target: &str) -> Command {
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command
        .current_dir(root)
        .args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(root.join(product.manifest))
        .args(["--filter-platform", target])
        .args(product.features);
    command
}

fn reachable_packages(metadata: &Metadata) -> Result<Vec<(&Package, Role)>, String> {
    let packages: HashMap<_, _> = metadata
        .packages
        .iter()
        .map(|package| (package.id.as_str(), package))
        .collect();
    let nodes: HashMap<_, _> = metadata
        .resolve
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let mut pending = vec![(metadata.resolve.root.as_str(), Role::Runtime)];
    let mut visited = HashSet::new();
    let mut result = Vec::new();
    while let Some((id, role)) = pending.pop() {
        let package = packages
            .get(id)
            .ok_or_else(|| format!("Missing Cargo package {id}"))?;
        let role = if package
            .targets
            .iter()
            .any(|target| target.kind.iter().any(|kind| kind == "proc-macro"))
        {
            Role::CompileTime
        } else {
            role
        };
        if !visited.insert((id, role)) {
            continue;
        }
        let node = nodes
            .get(id)
            .ok_or_else(|| format!("Missing Cargo graph node {id}"))?;
        result.push((*package, role));
        for dependency in &node.deps {
            if dependency.dep_kinds.is_empty() {
                return Err(format!(
                    "Missing Cargo dependency kinds for {id} -> {}",
                    dependency.pkg
                ));
            }
            for kind in &dependency.dep_kinds {
                match kind.kind {
                    Some(Kind::Dev) => {}
                    Some(Kind::Build) => pending.push((&dependency.pkg, Role::CompileTime)),
                    _ => pending.push((&dependency.pkg, role)),
                }
            }
        }
    }
    Ok(result)
}

fn license_problem(license: Option<&str>, allowed: &[String]) -> Option<String> {
    let Some(license) = license.filter(|license| !license.trim().is_empty()) else {
        return Some("does not declare an SPDX license expression".into());
    };
    // Cargo still accepts slash-separated alternatives in older manifests.
    // Normalize only that separator and validate the remaining expression strictly.
    let expression = license.replace('/', " OR ");
    let expression = match Expression::parse(&expression) {
        Ok(expression) => expression,
        Err(error) => return Some(format!("declares invalid license {license:?}: {error}")),
    };
    if !expression.evaluate(|requirement| {
        let requirement = requirement.to_string();
        allowed
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(&requirement))
    }) {
        return Some(format!(
            "requires license {license:?}, outside the allowlist"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_spdx_alternatives_conjunctions_and_exceptions() {
        let allowed = ["MIT".into(), "Apache-2.0".into()];
        for expression in [
            "MIT OR Zlib",
            "MIT OR Zlib AND ISC",
            "(GPL-3.0-only AND ISC) OR (MIT AND Apache-2.0)",
            "MIT/Apache-2.0",
            "(Apache-2.0 WITH LLVM-exception) OR MIT",
        ] {
            assert_eq!(
                license_problem(Some(expression), &allowed),
                None,
                "{expression}"
            );
        }
        for expression in [
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "MIT AND Zlib",
            "Apache-2.0 WITH LLVM-exception",
            "MIT OR NotAnSpdxIdentifier",
        ] {
            assert!(
                license_problem(Some(expression), &allowed).is_some(),
                "{expression}"
            );
        }
        assert!(license_problem(None, &allowed).is_some());
        let exception = ["Apache-2.0 WITH LLVM-exception".into()];
        assert_eq!(
            license_problem(Some("Apache-2.0 WITH LLVM-exception"), &exception),
            None
        );
    }

    #[test]
    fn reaches_normal_and_build_dependencies_and_excludes_dev_and_inactive_packages() {
        let package = |id: &str, license: &str| {
            let kind = if id == "macro" { "proc-macro" } else { "lib" };
            json!({"id":id, "name":id, "version":"1", "manifest_path":"Cargo.toml",
                   "source":"registry+test", "license":license, "targets":[{"kind":[kind]}]})
        };
        let metadata: Metadata = serde_json::from_value(json!({
            "packages":[
                package("root", "MIT"), package("normal", "MIT OR Zlib"),
                package("build", "MIT"), package("build-child", "MIT AND Zlib"),
                package("dev", "GPL-3.0-only"), package("inactive", "GPL-3.0-only"),
                package("shared", "Apache-2.0"), package("macro", "MIT")
            ],
            "resolve":{"root":"root","nodes":[
                {"id":"root","deps":[
                    {"pkg":"normal","dep_kinds":[{"kind":null}]},
                    {"pkg":"build","dep_kinds":[{"kind":"build"}]},
                    {"pkg":"dev","dep_kinds":[{"kind":"dev"}]},
                    {"pkg":"shared","dep_kinds":[{"kind":"dev"},{"kind":null}]},
                    {"pkg":"macro","dep_kinds":[{"kind":null}]}
                ]},
                {"id":"normal","deps":[]},
                {"id":"build","deps":[{"pkg":"build-child","dep_kinds":[{"kind":null}]}]},
                {"id":"build-child","deps":[]},
                {"id":"dev","deps":[]},
                {"id":"shared","deps":[]},
                {"id":"macro","deps":[{"pkg":"shared","dep_kinds":[{"kind":null}]}]}
            ]}
        }))
        .unwrap();
        let packages = reachable_packages(&metadata).unwrap();
        assert_eq!(
            packages
                .iter()
                .map(|(package, role)| (package.name.as_str(), *role))
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                ("root", Role::Runtime),
                ("normal", Role::Runtime),
                ("build", Role::CompileTime),
                ("build-child", Role::CompileTime),
                ("shared", Role::Runtime),
                ("shared", Role::CompileTime),
                ("macro", Role::CompileTime),
            ])
        );
        let allowed = ["MIT".into(), "Apache-2.0".into()];
        let denied = packages
            .into_iter()
            .filter(|(package, _)| license_problem(package.license.as_deref(), &allowed).is_some())
            .map(|(package, role)| (package.name.as_str(), role))
            .collect::<Vec<_>>();
        assert_eq!(denied, [("build-child", Role::CompileTime)]);
    }

    #[test]
    fn metadata_command_uses_locked_native_profiles() {
        for target in TARGETS {
            for product in &PRODUCTS {
                let command = metadata_command(Path::new("."), product, target);
                let args = command
                    .get_args()
                    .map(|arg| arg.to_str().unwrap())
                    .collect::<Vec<_>>();
                assert!(args.contains(&"--locked"));
                assert!(args
                    .windows(2)
                    .any(|args| args == ["--filter-platform", target]));
                assert_eq!(
                    args.windows(2)
                        .any(|args| args == ["--features", "release-cli"]),
                    product.name == "CLI"
                );
            }
        }
        assert_eq!(TARGETS.into_iter().collect::<HashSet<_>>().len(), 6);
    }
}
