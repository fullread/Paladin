//! Decode a Wayland text/uri-list before handing any entries to the importer.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

pub(super) fn paths(bytes: &[u8]) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for (index, line) in bytes.split(|&b| b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.trim_ascii().is_empty() || line.starts_with(b"#") {
            continue;
        }
        paths.push(local_path(line).map_err(|reason| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Cannot read line {} of the dropped file list. {reason}",
                    index + 1
                ),
            )
        })?);
    }
    if paths.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The drop contained no file paths.",
        ));
    }
    Ok(paths)
}

fn local_path(uri: &[u8]) -> Result<PathBuf, &'static str> {
    let (_, mut path) = uri
        .split_at_checked(5)
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case(b"file:"))
        .ok_or("Only local files and folders can be imported.")?;
    if let Some(rest) = path.strip_prefix(b"//") {
        let slash = rest
            .iter()
            .position(|&b| b == b'/')
            .ok_or("Missing file path.")?;
        let (host, absolute) = rest.split_at(slash);
        if !host.is_empty() && !host.eq_ignore_ascii_case(b"localhost") {
            return Err("Remote file locations cannot be imported.");
        }
        path = absolute;
    }
    if !path.starts_with(b"/")
        || path
            .iter()
            .any(|&b| b.is_ascii_control() || matches!(b, b'?' | b'#'))
    {
        return Err("Expected an absolute file path without a query or fragment.");
    }
    // percent_decode would otherwise treat a malformed escape as a literal '%'.
    for escape in path.split(|&b| b == b'%').skip(1) {
        if escape.len() < 2 || !escape[..2].iter().all(u8::is_ascii_hexdigit) {
            return Err("Invalid percent escape in the file path.");
        }
    }
    let decoded: Vec<u8> = percent_encoding::percent_decode(path).collect();
    if decoded.contains(&0) {
        return Err("A file path cannot contain a NUL byte.");
    }
    Ok(OsString::from_vec(decoded).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_file_uris_preserve_order_and_unix_bytes() {
        let files = paths(
            b"# header\r\nfile:///tmp/a%20b%23%3F%25+%FE\r\n\r\nFILE://LOCALHOST/tmp/%ff\nfile:/tmp/%2520",
        )
        .unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].as_os_str().as_encoded_bytes(), b"/tmp/a b#?%+\xfe");
        assert_eq!(files[1].as_os_str().as_encoded_bytes(), b"/tmp/\xff");
        assert_eq!(files[2].as_os_str(), "/tmp/%20");
    }

    #[test]
    fn invalid_or_remote_uri_rejects_the_entire_drop() {
        for uri in [
            "https://example.com/a",
            "file://other/tmp/a",
            "file://localhost@other/tmp/a",
            "file:relative",
            "file://localhost",
            "file:///tmp/a?b",
            "file:///tmp/a#b",
            "file:///tmp/%",
            "file:///tmp/%0",
            "file:///tmp/%GG",
            "file:///tmp/%00",
            "file:///tmp/\0",
        ] {
            let batch = format!("file:///tmp/first\r\n{uri}\r\nfile:///tmp/last");
            let error = paths(batch.as_bytes()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("line 2"), "{uri}");
        }
        assert!(paths(b"").is_err());
        assert!(paths(b"\r\n# comment\n").is_err());
    }
}
