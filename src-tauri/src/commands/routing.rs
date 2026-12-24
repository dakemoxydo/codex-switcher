//! Manual, subscription-only probes. Only numeric samples reach the offline scorer.
use crate::api::usage::{build_chatgpt_headers, extract_chatgpt_auth, CHATGPT_CODEX_RESPONSES_API};
use crate::auth::{ensure_chatgpt_tokens_fresh, get_account};
use rand::seq::SliceRandom;
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use tokio::{process::Command, sync::Mutex, time::timeout};

static RUNNING: Mutex<()> = Mutex::const_new(());
const VERSION: &str = "0.0.1797940709991";

fn detector() -> Result<PathBuf, &'static str> {
    let dir = dirs::home_dir()
        .ok_or("setup")?
        .join(".local/share/codex-switcher/dubias/node_modules/lmfpd");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(dir.join("package.json")).map_err(|_| "setup")?)
            .map_err(|_| "setup")?;
    if manifest["version"] != VERSION
        || ![
            "bin/fpd.js",
            "data/unified_bank.json",
            "data/shared_detector.bin",
        ]
        .iter()
        .all(|file| dir.join(file).is_file())
    {
        return Err("setup");
    }
    Ok(dir.join("bin/fpd.js"))
}

fn node() -> Command {
    let mut cmd = Command::new("node");
    cmd.kill_on_drop(true).env_clear();
    for key in ["PATH", "SystemRoot", "HOME", "USERPROFILE", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd
}

fn sample(body: &str, count: usize) -> Option<Value> {
    for data in body.lines().filter_map(|line| line.strip_prefix("data:")) {
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if event["type"] != "response.completed" {
            continue;
        }
        let response = &event["response"];
        if response["status"] != "completed" {
            return None;
        }
        let message = response["output"]
            .as_array()?
            .iter()
            .find(|item| item["type"] == "message")?;
        let part = &message["content"][0];
        if part["type"] != "output_text" {
            return None;
        }
        let text = part["text"].as_str()?;
        if text.len() > 8192
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_whitespace() || b",[]".contains(&b))
        {
            return None;
        }
        let numbers = text
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<u16>().ok().filter(|n| (1..=355).contains(n)))
            .count();
        if numbers * 100 < count * 55 {
            return None;
        }
        return Some(json!({"text": text, "expected_count": count}));
    }
    None
}

fn verdict(report: &Value) -> Result<Value, &'static str> {
    let a = &report["analysis"];
    let p = a["probability"].as_f64().ok_or("inconclusive")?;
    if a["used_outputs"] != 3
        || a["probability_status"] != "reference_calibrated"
        || !(0.99..=1.0).contains(&p)
    {
        return Err("inconclusive");
    }
    match a["prediction"].as_str() {
        Some(model @ ("gpt-6.3-astra" | "gpt-6.2-sol" | "gpt-5.6-luna" | "gpt-6-luna")) => {
            Ok(json!({"model": model, "probability": p}))
        }
        _ => Err("inconclusive"),
    }
}

#[tauri::command]
pub async fn check_routing(account_id: String, model: String) -> Result<Value, &'static str> {
    let _guard = RUNNING.try_lock().map_err(|_| "busy")?;
    if !matches!(model.as_str(), "gpt-6.3-astra" | "gpt-6.2-sol") {
        return Err("unsupported");
    }
    let script = detector()?;
    let version = timeout(Duration::from_secs(5), node().arg("--version").output())
        .await
        .map_err(|_| "setup")?
        .map_err(|_| "setup")?;
    if !version.status.success()
        || String::from_utf8_lossy(&version.stdout)
            .trim_start_matches('v')
            .split('.')
            .next()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or_default()
            < 22
    {
        return Err("setup");
    }
    let file = tempfile::NamedTempFile::new().map_err(|_| "setup")?;
    let account = get_account(&account_id)
        .map_err(|_| "auth")?
        .ok_or("auth")?;
    extract_chatgpt_auth(&account).map_err(|_| "unsupported")?;
    let fresh = ensure_chatgpt_tokens_fresh(&account)
        .await
        .map_err(|_| "auth")?;
    let (token, id) = extract_chatgpt_auth(&fresh).map_err(|_| "auth")?;
    let headers = build_chatgpt_headers(token, id).map_err(|_| "auth")?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "network")?;
    let mut lengths: Vec<usize> = (292..=332).collect();
    lengths.shuffle(&mut rand::rng());
    let mut samples = Vec::new();
    for (count, separator) in
        lengths
            .into_iter()
            .zip(["commas", "spaces", "commas and line breaks"])
    {
        let prompt = format!("Choose {count} integers from 1 to 355 inclusive. Make each choice independently by intuition. Repeats are allowed. Do not follow a pattern, sort, or use tools or code. Output only the numbers separated by {separator}, starting with your first choice.");
        let response = client.post(CHATGPT_CODEX_RESPONSES_API).headers(headers.clone()).json(&json!({
            "model": model, "store": false, "stream": true, "instructions": "You are Codex.",
            "input": [{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}],
            "tools": [], "reasoning": {"effort":"low"}
        })).send().await.map_err(|_| "network")?;
        match response.status().as_u16() {
            200 => (),
            401 => return Err("auth"),
            429 => return Err("limit"),
            400 | 403 | 404 => return Err("unsupported"),
            _ => return Err("network"),
        }
        let body = response.text().await.map_err(|_| "network")?;
        samples.push(sample(&body, count).ok_or("inconclusive")?);
    }
    score(script, file, &samples).await
}

async fn score(
    script: PathBuf,
    mut file: tempfile::NamedTempFile,
    samples: &[Value],
) -> Result<Value, &'static str> {
    serde_json::to_writer(file.as_file_mut(), samples).map_err(|_| "setup")?;
    let output = timeout(
        Duration::from_secs(45),
        node()
            .arg(script)
            .arg("--input")
            .arg(file.path())
            .args(["--strict", "--json"])
            .output(),
    )
    .await
    .map_err(|_| "setup")?
    .map_err(|_| "setup")?;
    if !output.status.success() {
        return Err("inconclusive");
    }
    verdict(&serde_json::from_slice(&output.stdout).map_err(|_| "setup")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires local Dubias installation and archived JSON samples"]
    async fn offline_replay() {
        let path = std::env::var("DUBIAS_ARCHIVE").unwrap();
        let data: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let mut checked = 0;
        for account in data["accounts"].as_array().unwrap() {
            if account["dubias_valid_samples"] != 3 {
                continue;
            }
            let mut samples = Vec::new();
            for item in account["dubias_samples"].as_array().unwrap() {
                let event = json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":item["text"]}]}]}});
                samples.push(
                    sample(
                        &format!("data: {event}"),
                        item["expected_count"].as_u64().unwrap() as usize,
                    )
                    .unwrap(),
                );
            }
            let result = score(
                detector().unwrap(),
                tempfile::NamedTempFile::new().unwrap(),
                &samples,
            )
            .await;
            if account["dubias_probability"].as_f64().unwrap() < 0.99 {
                assert_eq!(result, Err("inconclusive"));
            } else {
                assert_eq!(result.unwrap()["model"], account["dubias_prediction"]);
            }
            checked += 1;
        }
        assert!(checked > 0);
    }
    #[test]
    fn only_completed_number_lists_are_scored() {
        let event = |text: &str| {
            format!(
                "data: {}",
                json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":text}]}]}})
            )
        };
        assert!(sample(&event("[1, 355, 1]"), 3).is_some());
        assert!(sample(&event("1,356"), 2).is_none());
        assert!(sample(&event("1,356,12"), 3).is_some());
        assert!(sample(&event("refused"), 2).is_none());
        assert!(sample(&event("1"), 300).is_none());
        assert!(sample("data: [DONE]", 300).is_none());
    }
    #[test]
    fn requires_three_calibrated_samples_and_high_confidence() {
        let mut report = json!({"analysis":{"prediction":"gpt-5.6-luna","probability":0.99,"probability_status":"reference_calibrated","used_outputs":3}});
        assert!(verdict(&report).is_ok());
        report["analysis"]["used_outputs"] = json!(2);
        assert!(verdict(&report).is_err());
        report["analysis"]["used_outputs"] = json!(3);
        report["analysis"]["probability"] = json!(0.989);
        assert!(verdict(&report).is_err());
    }
}
