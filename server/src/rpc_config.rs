//! Resolve RPC endpoints once at startup. Paths, URLs and parser errors can contain secrets.
use crate::upstream::Services;
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
};

pub(super) const SOLANA: &str = "https://api.mainnet-beta.solana.com";
pub(super) const AVALANCHE: &str = "https://api.avax.network/ext/bc/C/rpc";
const LIMIT: u64 = 2048;

// Deliberately omit Debug. GetBlock credentials are part of the URL path.
pub(super) struct Endpoints {
    solana: String,
    avalanche: String,
}

impl Endpoints {
    pub(super) fn apply(self, services: &mut Services) {
        services.rpc_url = self.solana;
        services.avax_url = self.avalanche;
    }
}

fn invalid() -> io::Error {
    io::Error::other("Invalid RPC configuration")
}

// Match the raw spelling before URL parsing can normalize hosts, paths or whitespace.
// Keep this in sync with GETBLOCK_RPC in deploy/release.py.
fn getblock(url: &str) -> bool {
    let Some((host, path)) = url
        .strip_prefix("https://shared.")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    let Some(label) = host.strip_suffix(".getblock.io") else {
        return false;
    };
    let id = path.strip_suffix('/').unwrap_or(path);
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn from_file(path: &str, public: &str) -> io::Result<String> {
    let metadata = fs::metadata(path).map_err(|_| invalid())?;
    if !metadata.is_file() || !(1..=LIMIT).contains(&metadata.len()) {
        return Err(invalid());
    }
    let file = File::open(path).map_err(|_| invalid())?;
    let mut body = String::new();
    (&file)
        .take(LIMIT)
        .read_to_string(&mut body)
        .map_err(|_| invalid())?;
    // Refuse files truncated or enlarged during the bounded read.
    if body.len() as u64 != metadata.len()
        || file.metadata().map_err(|_| invalid())?.len() != metadata.len()
    {
        return Err(invalid());
    }
    let url = body
        .strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(&body);
    if url != public && !getblock(url) {
        return Err(invalid());
    }
    Ok(url.to_owned())
}

fn setting(name: &str) -> io::Result<Option<String>> {
    env::var_os(name)
        .map(|v| v.into_string().map_err(|_| invalid()))
        .transpose()
}

pub(super) fn load() -> io::Result<Endpoints> {
    let direct = setting("CWALLET_RPC_URL")?;
    let solana_file = setting("CWALLET_RPC_URL_FILE")?;
    let avalanche_file = setting("CWALLET_AVALANCHE_RPC_URL_FILE")?;
    if (direct.is_some() && solana_file.is_some())
        || env::var_os("CWALLET_AVALANCHE_RPC_URL").is_some()
    {
        return Err(invalid());
    }
    let solana = if let Some(path) = solana_file {
        from_file(&path, SOLANA)?
    } else if let Some(url) = direct {
        // Preserve the operator-supplied Solana endpoint for local development.
        let parsed = reqwest::Url::parse(&url).map_err(|_| invalid())?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.has_host()
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(invalid());
        }
        url
    } else {
        SOLANA.into()
    };
    let avalanche = match avalanche_file {
        Some(path) => from_file(&path, AVALANCHE)?,
        None => AVALANCHE.into(),
    };
    Ok(Endpoints { solana, avalanche })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Profile;
    use uuid::Uuid;

    #[test]
    fn one_lowercase_dns_label_and_literal_path_segment_only() {
        for label in ["a", "1", "solana-mainnet", "avax-1", &"a".repeat(63)] {
            for id in ["A", "A_b-19/", "0"] {
                assert!(getblock(&format!(
                    "https://shared.{label}.getblock.io/{id}"
                )));
            }
        }
        for label in [
            "",
            "-us",
            "us-",
            "a.b",
            "test:443",
            "arm@region",
            "a_b",
            "A",
            "а",
            &"a".repeat(64),
        ] {
            assert!(!getblock(&format!(
                "https://shared.{label}.getblock.io/fixture"
            )));
        }
        for id in [
            "",
            "/",
            "a//",
            "key/extra",
            "one?arg",
            "two#part",
            "a.b",
            "a b",
            "a%2fb",
            "../key",
            "x\\y",
            "ab\n",
            "é",
        ] {
            assert!(!getblock(&format!(
                "https://shared.region.getblock.io/{id}"
            )));
        }
        for url in [
            "http://shared.region.getblock.io/fixture",
            "HTTPS://shared.region.getblock.io/fixture",
            "https://shared.region.getblock.io:443/fixture",
            "https://shared.region.getblock.io.evil.invalid/fixture",
            "https://shared.region.getblock.io@host.invalid/fixture",
            "https://a@shared.region.getblock.io/fixture",
            "https://shared.region.getblock.io./fixture",
            " https://shared.region.getblock.io/fixture",
        ] {
            assert!(!getblock(url));
        }
    }

    #[test]
    fn endpoints_are_read_once_bounded_and_network_specific() {
        let dir = env::temp_dir().join(format!("rpc-fixture-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("fixture-canary");
        let path = file.to_str().unwrap();
        for bad in [path, dir.to_str().unwrap()] {
            assert_eq!(
                from_file(bad, SOLANA).unwrap_err().to_string(),
                "Invalid RPC configuration"
            );
        }
        for (endpoint, other) in [(SOLANA, AVALANCHE), (AVALANCHE, SOLANA)] {
            for ending in ["", "\n", "\r\n"] {
                fs::write(&file, format!("{endpoint}{ending}")).unwrap();
                assert_eq!(from_file(path, endpoint).unwrap(), endpoint);
                assert!(from_file(path, other).is_err());
            }
            for bad in [
                String::new(),
                format!(" {endpoint}"),
                format!("{endpoint}/"),
                format!("{endpoint}\n\n"),
                format!("{endpoint}\r"),
                format!("{endpoint}\nfixture-canary"),
                format!("{endpoint}?fixture-canary"),
            ] {
                fs::write(&file, bad).unwrap();
                assert_eq!(
                    from_file(path, endpoint).unwrap_err().to_string(),
                    "Invalid RPC configuration"
                );
            }
        }
        fs::write(&file, [0xff, 0xff]).unwrap();
        assert!(from_file(path, SOLANA).is_err());
        let prefix = "https://shared.region.getblock.io/";
        let max = format!("{prefix}{}", "a".repeat(LIMIT as usize - prefix.len()));
        fs::write(&file, &max).unwrap();
        assert_eq!(from_file(path, SOLANA).unwrap(), max);
        fs::write(&file, format!("{max}\n")).unwrap();
        assert!(from_file(path, SOLANA).is_err());

        let mut service = Services::production(
            Profile::configured("provider='ollama'\nmodel='fixture'", |_| None).unwrap(),
        );
        assert_eq!(service.rpc_url, SOLANA);
        assert_eq!(service.avax_url, AVALANCHE);
        let sol = "https://shared.sol.getblock.io/fixture_1/";
        let avax = "https://shared.avax.getblock.io/fixture_2";
        fs::write(&file, format!("{sol}\n")).unwrap();
        let solana = from_file(path, SOLANA).unwrap();
        fs::write(&file, format!("{avax}\r\n")).unwrap();
        let avalanche = from_file(path, AVALANCHE).unwrap();
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
        Endpoints { solana, avalanche }.apply(&mut service);
        assert_eq!(service.rpc_url, sol);
        assert_eq!(service.avax_url, avax);
    }
}
