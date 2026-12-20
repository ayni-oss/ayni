use super::{Change, Error, read};
use crate::application::CiProvider;
use ayni_core::sha256_hex;
use std::path::Path;

pub(super) const GITLAB: &str = ".gitlab-ci.yml";
const GITHUB: &str = ".github/workflows/ayni.yml";
const SCRIPT: &str = "ci/ayni.sh";
const BEGIN: &str = "# AYNI:CI:BEGIN sha256:";
const END: &str = "# AYNI:CI:END";
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn changes(
    root: &Path,
    provider: CiProvider,
    image: Option<&str>,
) -> Result<Vec<Change>, Error> {
    if let Some(image) = image {
        validate_image(image)?;
    }
    let mut files = vec![(
        SCRIPT,
        include_str!("check.sh").replace("@VERSION@", VERSION),
    )];
    if provider != CiProvider::Gitlab {
        files.push((GITHUB, github(image)));
    }
    if provider != CiProvider::Github {
        files.push((GITLAB, gitlab(image)));
    }
    let mut changes = Vec::new();
    for (name, body) in files {
        let path = root.join(name);
        let before = read(&path)?;
        let after = merge(name, before.as_deref(), &body)?;
        if before.as_deref() != Some(&after) {
            changes.push(Change::new(path, before, after));
        }
    }
    Ok(changes)
}

fn validate_image(image: &str) -> Result<(), Error> {
    let invalid = || {
        Error::input(
            "--image requires an immutable repository image <name>@sha256:<64 lowercase hex characters>",
        )
    };
    let (name, digest) = image.split_once("@sha256:").ok_or_else(invalid)?;
    let valid_name = !name.is_empty()
        && name.len() <= 255
        && name.split('/').all(|segment| {
            segment.starts_with(|c: char| c.is_ascii_alphanumeric())
                && segment.ends_with(|c: char| c.is_ascii_alphanumeric())
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
        });
    if !valid_name
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(invalid());
    }
    Ok(())
}

fn merge(name: &str, previous: Option<&str>, body: &str) -> Result<String, Error> {
    let block = format!("{BEGIN}{}\n{body}{END}\n", sha256_hex(body.as_bytes()));
    let Some(previous) = previous else {
        return Ok(block);
    };
    let conflict = || {
        Error::input(format!(
            "refusing to overwrite {name}: conflicting or edited CI configuration"
        ))
    };
    let (prefix, suffix) = if previous.contains("# AYNI:CI:") {
        surroundings(previous).ok_or_else(conflict)?
    } else {
        if name != GITLAB {
            return Err(conflict());
        }
        (previous, "")
    };
    if name == GITLAB {
        validate_surroundings(prefix)?;
        validate_surroundings(suffix)?;
    } else if !prefix.is_empty() || !suffix.is_empty() {
        return Err(conflict());
    }
    let separator = if prefix.is_empty() || prefix.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    Ok(format!("{prefix}{separator}{block}{suffix}"))
}

fn surroundings(previous: &str) -> Option<(&str, &str)> {
    let (prefix, rest) = previous.split_once(BEGIN)?;
    let (digest, rest) = rest.split_once('\n')?;
    let (original, suffix) = rest.split_once("# AYNI:CI:END\n")?;
    if sha256_hex(original.as_bytes()) != digest
        || (!prefix.is_empty() && !prefix.ends_with('\n'))
        || previous.matches("# AYNI:CI:").count() != 2
    {
        return None;
    }
    Some((prefix, suffix))
}

// Accept the common inline and indented forms for a literal test stage.
// Leave anchors, nested sequences and computed stage lists to the owner.
fn includes_test(line: &str, following: std::str::Lines<'_>) -> bool {
    let literal = |value: &str| matches!(value.trim(), "test" | "'test'" | "\"test\"");
    let Some((_, value)) = line.split_once(':') else {
        return false;
    };
    let value = value.split('#').next().unwrap_or_default().trim();
    if let Some(list) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return list.split(',').any(literal);
    }
    value.is_empty()
        && following
            .take_while(|line| line.starts_with([' ', '#']) || line.is_empty())
            .filter_map(|line| line.trim_start().strip_prefix("- "))
            .any(|item| literal(item.split('#').next().unwrap_or_default()))
}

// Only append a job to an ordinary block mapping. Arbitrary YAML rewrites
// (including custom pipeline rules and stage ordering) belong to the owner.
fn validate_surroundings(text: &str) -> Result<(), Error> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.is_empty() || line.starts_with([' ', '#']) {
            continue;
        }
        let key = line
            .split_once(':')
            .map(|(key, _)| key.trim().trim_matches(['\'', '"']));
        if key == Some("stages") && includes_test(line, lines.clone()) {
            continue;
        }
        if matches!(key, None | Some("ayni-quality" | "workflow" | "stages"))
            || line.starts_with(['[', '{', '-', '%', '?'])
            || line.starts_with("...")
        {
            return Err(Error::input(
                "cannot safely add ayni-quality to .gitlab-ci.yml with conflicting jobs, a missing test stage, workflow rules or complex YAML. Review the existing pipeline first.",
            ));
        }
    }
    Ok(())
}

pub(super) fn job(text: &str) -> &str {
    let start = text.find(BEGIN).expect("generated CI header");
    let end = text.find(END).expect("generated CI footer") + END.len();
    &text[start..end]
}

fn github(image: Option<&str>) -> String {
    let (container, cache, launch) = if let Some(reference) = image {
        (
            format!(
                "    container:\n      image: '{reference}'\n      options: --user 1001:1001\n"
            ),
            "",
            "prebuilt",
        )
    } else {
        (String::new(), include_str!("github-cache.yml"), "docker")
    };
    include_str!("github.yml")
        .replace("@CONTAINER@\n", &container)
        .replace("@CACHE@\n", cache)
        .replace("@LAUNCH@", launch)
        .replace("@VERSION@", VERSION)
}

fn gitlab(image: Option<&str>) -> String {
    let (runner, launch) = if let Some(reference) = image {
        (
            format!("  image:\n    name: '{reference}'\n    entrypoint: [\"\"]\n"),
            "prebuilt",
        )
    } else {
        (include_str!("gitlab-cache.yml").to_owned(), "docker")
    };
    include_str!("gitlab.yml")
        .replace("@RUNNER@\n", &runner)
        .replace("@LAUNCH@", launch)
        .replace("@VERSION@", VERSION)
}
