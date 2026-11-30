use std::{
    fmt,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use eframe::egui;
use serde_json::Value;

const ENDPOINT: &str =
    "https://api.github.com/repos/Takayuki-Ishimaru/docredock/releases?per_page=10";
const RELEASE_TAG_PATH: &str = "/Takayuki-Ishimaru/docredock/releases/tag/";
const MAX_RESPONSE: u64 = 512 * 1024;
const RETRY_DELAY: Duration = Duration::from_secs(10);
const NETWORK_FAILURE: &str =
    "更新情報を取得できませんでした。インターネット接続を確認してください。";
const RESPONSE_TOO_LARGE: &str = "更新情報の応答が大きすぎます。";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version([i32; 4]);

impl Version {
    fn parse(tag: &str) -> Option<Self> {
        let tag = tag.trim();
        let tag = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
        let release = tag.split_once('-').map_or(tag, |(release, _)| release);
        let mut version = [-1; 4];
        for (index, component) in release.split('.').enumerate() {
            if component.is_empty() || !component.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            *version.get_mut(index)? = component.parse().ok()?;
        }
        (version[1] >= 0).then_some(Self(version))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0[0], self.0[1])?;
        if self.0[2] > 0 || self.0[3] > 0 {
            write!(f, ".{}", self.0[2])?;
        }
        if self.0[3] > 0 {
            write!(f, ".{}", self.0[3])?;
        }
        Ok(())
    }
}

struct Release {
    version: Version,
    url: String,
}

type UpdateResult = Result<Option<Release>, &'static str>;

#[derive(Default)]
pub(crate) struct Checker {
    pending: Option<(Receiver<UpdateResult>, bool)>,
    last_requested: Option<Instant>,
    result: Option<UpdateResult>,
}

impl Checker {
    pub(crate) fn start(&mut self, context: &egui::Context, startup: bool) {
        if disabled() {
            return;
        }
        self.start_with(context, startup, check);
    }

    fn start_with(
        &mut self,
        context: &egui::Context,
        startup: bool,
        request: impl FnOnce() -> UpdateResult + Send + 'static,
    ) {
        if self.pending.is_some()
            || self
                .last_requested
                .is_some_and(|last| last.elapsed() < RETRY_DELAY)
        {
            return;
        }
        self.last_requested = Some(Instant::now());
        self.result = None;
        let (sender, receiver) = mpsc::channel();
        let context = context.clone();
        match std::thread::Builder::new()
            .name("docredock-update".into())
            .spawn(move || {
                let _ = sender.send(request());
                context.request_repaint();
            }) {
            Ok(_) => self.pending = Some((receiver, startup)),
            Err(_) if !startup => self.result = Some(Err(NETWORK_FAILURE)),
            Err(_) => {}
        }
    }

    pub(crate) fn poll(&mut self, context: &egui::Context) {
        let Some((receiver, startup)) = &self.pending else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(NETWORK_FAILURE),
            Err(TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(250));
                return;
            }
        };
        if !startup || result.is_ok() {
            self.result = Some(result);
        }
        self.pending = None;
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("v{}", docredock_rust::VERSION));
            if disabled() {
                return;
            }
            let recent = self
                .last_requested
                .is_some_and(|last| last.elapsed() < RETRY_DELAY);
            let processing = self.pending.is_some();
            let label = if processing {
                "更新を確認中…"
            } else {
                "更新を確認"
            };
            if ui
                .add_enabled(!processing && !recent, egui::Button::new(label))
                .clicked()
            {
                self.start(ui.ctx(), false);
            }
            if let Some(last) = self.last_requested
                && let Some(remaining) = RETRY_DELAY.checked_sub(last.elapsed())
                && !remaining.is_zero()
            {
                ui.ctx().request_repaint_after(remaining);
            }
        });
        let Some(result) = &self.result else { return };
        let mut dismiss = false;
        let mut open_failed = false;
        ui.horizontal_wrapped(|ui| {
            match result {
                Ok(Some(release)) => {
                    ui.label(format!(
                        "新しいバージョン v{} を利用できます。",
                        release.version
                    ));
                    if ui.button("リリースページを開く").clicked()
                        && trusted_release_url(&release.url)
                    {
                        open_failed = open::that_detached(&release.url).is_err();
                    }
                }
                Ok(None) => {
                    ui.label("DocRedockは最新です。");
                }
                Err(message) => {
                    ui.colored_label(crate::ERROR, *message);
                }
            }
            dismiss = ui.small_button("閉じる").clicked();
        });
        if dismiss {
            self.result = None;
        } else if open_failed {
            self.result = Some(Err("リリースページを開けませんでした。"));
        }
    }
}

fn disabled() -> bool {
    std::env::var_os("DOCREDOCK_DISABLE_UPDATE_CHECK").is_some_and(|value| value == "1")
}

fn check() -> UpdateResult {
    let current = Version::parse(docredock_rust::VERSION).ok_or(NETWORK_FAILURE)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(7)))
        .build()
        .into();
    let mut response = agent
        .get(ENDPOINT)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", format!("DocRedock/{current}"))
        .call()
        .map_err(network_error)?;
    if !response.status().is_success() {
        return Err(NETWORK_FAILURE);
    }
    let body = response.body_mut();
    if body
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE)
    {
        return Err(RESPONSE_TOO_LARGE);
    }
    let body = body
        .with_config()
        .limit(MAX_RESPONSE)
        .read_to_vec()
        .map_err(network_error)?;
    parse_releases(&body, current)
}

fn network_error(error: ureq::Error) -> &'static str {
    match error {
        ureq::Error::StatusCode(403 | 429) => {
            "GitHubの更新確認が制限されています。後でもう一度お試しください。"
        }
        ureq::Error::Timeout(_) => "更新確認がタイムアウトしました。",
        ureq::Error::BodyExceedsLimit(_) => RESPONSE_TOO_LARGE,
        _ => NETWORK_FAILURE,
    }
}

fn parse_releases(body: &[u8], current: Version) -> UpdateResult {
    let releases: Vec<Value> =
        serde_json::from_slice(body).map_err(|_| "更新情報の形式を確認できませんでした。")?;
    let mut newest: Option<Release> = None;
    let mut rejected_newer = false;
    for item in releases {
        if item.get("draft").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(version) = item
            .get("tag_name")
            .and_then(Value::as_str)
            .and_then(Version::parse)
        else {
            continue;
        };
        if version <= current {
            continue;
        }
        let Some(url) = item
            .get("html_url")
            .and_then(Value::as_str)
            .filter(|url| trusted_release_url(url))
        else {
            rejected_newer = true;
            continue;
        };
        if newest
            .as_ref()
            .is_none_or(|release| release.version < version)
        {
            newest = Some(Release {
                version,
                url: url.to_owned(),
            });
        }
    }
    if newest.is_none() && rejected_newer {
        return Err("新しいリリースを検出しましたが、安全なリリースページを確認できませんでした。");
    }
    Ok(newest)
}

fn trusted_release_url(value: &str) -> bool {
    let Ok(uri) = value.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    let path = uri.path();
    uri.scheme_str() == Some("https")
        && authority.as_str().eq_ignore_ascii_case("github.com")
        && uri.query().is_none()
        && path
            .get(..RELEASE_TAG_PATH.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(RELEASE_TAG_PATH))
        && path.get(RELEASE_TAG_PATH.len()..).is_some_and(|tag| {
            Version::parse(tag).is_some()
                && tag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._+".contains(&byte))
        })
        && !value.contains('#')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_uses_the_highest_published_numeric_version_and_includes_public_beta() {
        let body = br#"[
            {"tag_name":"v9.0.0","html_url":"https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v9.0.0","draft":true},
            {"tag_name":"v0.2.10-beta.1","html_url":"https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.10-beta.1","prerelease":true},
            {"tag_name":"v0.2.9","html_url":"https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v0.2.9"}
        ]"#;
        let current = Version::parse(" 0.2.8 ").unwrap();
        let release = parse_releases(body, current).unwrap().unwrap();
        assert_eq!(release.version, Version::parse("V0.2.10").unwrap());
        assert!(release.url.ends_with("v0.2.10-beta.1"));
        assert!(parse_releases(body, release.version).unwrap().is_none());
    }

    #[test]
    fn rejects_cross_origin_and_ambiguous_release_links() {
        for link in [
            "http://github.com/Takayuki-Ishimaru/docredock/releases/tag/v1.0.0",
            "https://github.com@evil.test/Takayuki-Ishimaru/docredock/releases/tag/v1.0.0",
            "https://github.com:1234/Takayuki-Ishimaru/docredock/releases/tag/v1.0.0",
            "https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v1.0.0-%2f..",
            "https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v1.0.0?redirect=other",
            "https://github.com/Takayuki-Ishimaru/docredock/releases/tag/v1.0.0#other",
            "https://github.com/other/docredock/releases/tag/v1.0.0",
        ] {
            assert!(!trusted_release_url(link), "{link}");
        }
        let response = br#"[{"tag_name":"v1.0.0","html_url":"https://evil.test/update"}]"#;
        assert!(parse_releases(response, Version::parse("0.2").unwrap()).is_err());
        assert!(parse_releases(b"{}", Version::parse("0.2").unwrap()).is_err());
        assert_eq!(
            network_error(ureq::Error::StatusCode(429)),
            "GitHubの更新確認が制限されています。後でもう一度お試しください。"
        );
        assert_eq!(
            network_error(ureq::Error::BodyExceedsLimit(MAX_RESPONSE)),
            RESPONSE_TOO_LARGE
        );
    }

    #[test]
    fn suppresses_startup_failures_and_throttles_a_recheck() {
        let mut checker = Checker::default();
        let context = egui::Context::default();
        let (send, receive) = mpsc::channel();
        checker.start_with(&context, true, move || {
            receive.recv_timeout(Duration::from_secs(5)).unwrap();
            Err("offline")
        });
        checker.start_with(&context, false, || {
            panic!("a pending check must not start a second request")
        });
        send.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while checker.pending.is_some() && Instant::now() < deadline {
            checker.poll(&context);
            std::thread::yield_now();
        }
        assert!(checker.pending.is_none());
        assert!(checker.result.is_none());
        checker.start_with(&context, false, || {
            panic!("an immediate recheck must be throttled")
        });
        assert!(checker.pending.is_none());
    }
}
