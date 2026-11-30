use super::{
    check_destination, compare_hash, copy_original, digest, editable,
    portable::open_bound_projection, projection_sidecar, read_front_matter, text, verify_workspace,
    worksheet, Projection, Sidecar, Workspace, PROJECTION_MAP,
};
use crate::{
    export_targets,
    roundtrip_export::{export_baseline, Profile, RoundtripExported, SidecarForm},
    Error,
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, ffi::OsStr, path::Path};

pub(super) struct Mutation {
    pub id: Option<String>,
    pub part: String,
    pub kind: &'static str,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// A report over the verified Markdown projection and its baseline.
/// Before and after values contain the changed visible text.
#[derive(Debug)]
pub struct DiffReport {
    pub data: Value,
    pub valid: bool,
}

/// Finds supported edits without writing either input or restoration output.
pub fn diff(markdown: &Path) -> Result<DiffReport, Error> {
    let (projection, mut workspace) = open_revision(markdown)?;
    let planned = if workspace.projection_changed {
        let map = workspace.sidecar.read_metadata(PROJECTION_MAP)?;
        compare_hash(
            &digest(&map),
            &workspace.checksums[PROJECTION_MAP],
            PROJECTION_MAP,
        )?;
        let hash = &workspace.manifest["integrity"]["markdown_baseline_sha256"];
        let format = text(&workspace.manifest["source"], "format")?;
        if workspace.manifest["capabilities"]["editable_restore"] != true {
            Err(Error::Unsupported(
                "The edited projection has no supported editable source anchors.",
            ))
        } else if format == "xlsx" {
            worksheet::describe_edits(
                &projection.bytes,
                &workspace.baseline.graph,
                &map,
                hash,
                || {
                    let mut original = tempfile::tempfile()?;
                    copy_original(
                        &mut workspace.sidecar,
                        &workspace.source_member,
                        &workspace.manifest["source"],
                        workspace.original_size,
                        &mut original,
                    )?;
                    Ok(original)
                },
            )
        } else {
            editable::plan(
                &projection.bytes,
                &workspace.baseline.graph,
                &map,
                hash,
                format,
            )
            .map(|edits| {
                (
                    edits.into_iter().map(editable::Edit::describe).collect(),
                    BTreeSet::new(),
                )
            })
        }
    } else {
        Ok((Vec::new(), BTreeSet::new()))
    };
    let ((mut changes, prepared_parts), diagnostics) = match planned {
        Ok(changes) => (changes, Vec::new()),
        Err(Error::Unsupported(reason)) => (
            (Vec::new(), BTreeSet::new()),
            vec![json!({"code":"UnsupportedEdit","message":reason,"severity":"error"})],
        ),
        Err(error) => return Err(error),
    };
    changes.sort_by(|a, b| match (&a.id, &b.id) {
        (Some(left), Some(right)) => left.cmp(right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    let mut operations = Vec::with_capacity(changes.len());
    let mut nodes = Vec::with_capacity(changes.len());
    let mut parts: BTreeSet<_> = prepared_parts
        .into_iter()
        .map(|part| format!("/{}", part.trim_start_matches('/')))
        .collect();
    for (index, change) in changes.into_iter().enumerate() {
        let id = change
            .id
            .unwrap_or_else(|| format!("inserted_{}", index + 1));
        let part = format!("/{}", change.part.trim_start_matches('/'));
        parts.insert(part.clone());
        let mut operation = json!({"kind":change.kind,"node_id":id,"mutates_original":true});
        for (key, value) in [("before", change.before), ("after", change.after)] {
            if let Some(value) = value {
                operation[key] = json!({"id":id,"content":{"$kind":"text","text":value}});
            }
        }
        operations.push(operation);
        nodes.push(
            json!({"node_id":id,"part_uris":[part],"mutates_original":true,"reason":change.kind}),
        );
    }
    let mutated = !operations.is_empty();
    Ok(DiffReport {
        valid: diagnostics.is_empty(),
        data: json!({
            "patch_set":{"operations":operations,"has_original_mutations":mutated},
            "dirty_set":{"nodes":nodes,"dirty_part_uris":parts,"has_original_mutations":mutated},
            "diagnostics":diagnostics,
        }),
    })
}

/// Creates a new workspace from the supplied source while retaining the verified document ID.
/// The existing projection, original source and both sidecar forms are kept read-only.
pub fn rebase(
    markdown: &Path,
    source: &Path,
    output: Option<&Path>,
) -> Result<RoundtripExported, Error> {
    let (projection, workspace) = open_revision(markdown)?;
    let document_id = text(&workspace.manifest, "document_id")?;
    let destination = match output {
        Some(output) => std::path::absolute(output)?,
        None => {
            let mut name = projection
                .path
                .file_stem()
                .unwrap_or(OsStr::new("document"))
                .to_os_string();
            name.push("-rebased.md");
            projection.path.with_file_name(name)
        }
    };
    let sidecar = destination.with_extension("drmd");
    let sources = [projection.path, source.canonicalize()?];
    export_targets::validate(&sources, [destination.clone(), sidecar.clone()])
        .map_err(super::invalid)?;
    for output in [&destination, &sidecar] {
        check_destination(output, &workspace.sidecar.path, &sources, false)?;
    }
    export_baseline(
        &sources[1],
        &destination,
        true,
        false,
        Profile::RoundTrip,
        SidecarForm::Directory,
        Some(document_id),
    )
}

fn open_revision(markdown: &Path) -> Result<(Projection, Workspace), Error> {
    let projection = open_bound_projection(markdown)?;
    let path = projection_sidecar(&projection)?;
    let workspace = verify_workspace(Sidecar::open(path)?, &projection, None)?;
    let document_id = text(&workspace.manifest, "document_id")?;
    if read_front_matter(&projection.bytes)?.get("document_id") != Some(&document_id) {
        return Err(Error::InvalidInput(
            "The projection is missing its verified document ID.",
        ));
    }
    Ok((projection, workspace))
}
