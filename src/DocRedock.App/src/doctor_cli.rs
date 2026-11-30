use docredock_rust::{ocr, VERSION};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io::{self, Write},
};

struct Capability {
    id: &'static str,
    status: &'static str,
    tier: &'static str,
    provider: Option<&'static str>,
    action: Option<&'static str>,
}

impl Capability {
    fn json(&self) -> Value {
        json!({
            "id": self.id, "status": self.status, "tier": self.tier,
            "provider": self.provider, "action": self.action,
        })
    }
}

pub(crate) fn run(args: &[OsString], out: &mut impl Write, err: &mut impl Write) -> io::Result<u8> {
    let (mut strict, mut as_json) = (false, false);
    for argument in args {
        match argument.to_str() {
            Some("--strict") => strict = true,
            Some("--json") => as_json = true,
            _ => {
                writeln!(err, "Use doctor [--json] [--strict] without an input file.")?;
                return Ok(2);
            }
        }
    }
    let mut capabilities = [
        "docx-readable",
        "xlsx-readable",
        "pptx-readable",
        "pdf-text",
    ]
    .into_iter()
    .map(|id| Capability {
        id,
        status: "ready",
        tier: "required",
        provider: None,
        action: None,
    })
    .collect::<Vec<_>>();
    let (provider, languages) = ocr::probe_languages();
    let setup_action = if provider == "rten" {
        "Check the recognition and detection models in DOCREDOCK_OCR_MODELS."
    } else {
        "Install Tesseract with English and Japanese language data."
    };
    let mut optional = |id, status, provider, action| {
        capabilities.push(Capability {
            id,
            status,
            tier: "optional",
            provider: Some(provider),
            action,
        });
    };
    for (language, id) in [("eng", "ocr-eng"), ("jpn", "ocr-jpn")] {
        if languages.contains(&language) {
            optional(id, "ready", provider, None);
        } else {
            optional(id, "unavailable", provider, Some(setup_action));
        }
    }
    let ocr_status = match languages.len() {
        0 => "unavailable",
        1 => "partial",
        _ => "ready",
    };
    optional(
        "ocr-engine",
        ocr_status,
        provider,
        (ocr_status != "ready").then_some(setup_action),
    );
    if provider == "rten" {
        optional(
            "ocr-native",
            ocr_status,
            provider,
            (ocr_status != "ready").then_some(setup_action),
        );
    } else {
        optional(
            "ocr-native",
            "unavailable",
            "rten",
            Some("Configure recognition and detection models with DOCREDOCK_OCR_MODELS."),
        );
    }
    optional("pdf-rasterizer", "ready", "hayro", None);
    optional(
        "mermaid-render",
        "partial",
        "native-rust",
        Some("Preview the diagram to confirm that its syntax is supported by the native Mermaid renderer."),
    );

    let required_ready = capabilities
        .iter()
        .all(|item| item.tier != "required" || item.status == "ready");
    let gaps = capabilities
        .iter()
        .filter(|item| item.status != "ready")
        .map(|item| item.id)
        .collect::<Vec<_>>();
    let optional_gaps = capabilities
        .iter()
        .filter(|item| item.tier == "optional" && item.status != "ready")
        .map(|item| item.id)
        .collect::<Vec<_>>();
    let code = u8::from(!required_ready || (strict && !gaps.is_empty()));
    if as_json {
        writeln!(
            out,
            "{}",
            json!({
                "schema_version": "1", "version": VERSION, "runtime": "rust",
                "capabilities": capabilities.iter().map(Capability::json).collect::<Vec<_>>(),
                "strict": strict, "exit_code": code,
                "summary": {
                    "required_ready": required_ready,
                    "optional_gaps": optional_gaps,
                    "strict_failures": gaps,
                },
            })
        )?;
    } else {
        writeln!(out, "DocRedock {VERSION}")?;
        for item in capabilities {
            writeln!(out, "  {:16} {} ({})", item.id, item.status, item.tier)?;
            if let Some(action) = item.action {
                writeln!(out, "    {action}")?;
            }
        }
        let state = if required_ready { "ready" } else { "NOT ready" };
        writeln!(out, "Required capabilities: {state}")?;
        writeln!(out, "Optional gaps: {}", optional_gaps.join(", "))?;
        writeln!(out, "Exit code: {code}")?;
    }
    Ok(code)
}
