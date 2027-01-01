//! File-open filters. Save dialogs keep one canonical default extension.

pub(super) fn open(label: &str, extensions: &[&str]) -> rfd::FileDialog {
    // Zenity and some portal backends match literal, case-sensitive globs.
    #[cfg(target_os = "linux")]
    let extensions = &extensions
        .iter()
        .flat_map(|ext| spellings(ext))
        .collect::<Vec<_>>();
    rfd::FileDialog::new()
        .add_filter(label, extensions)
        .add_filter("All files", &["*"])
}

/// All case variants of the short ASCII extensions used by our open dialogs.
#[cfg(any(target_os = "linux", test))]
fn spellings(extension: &str) -> Vec<String> {
    let mut variants = vec![String::new()];
    for letter in extension.chars() {
        for i in 0..variants.len() {
            variants.push(format!("{}{}", variants[i], letter.to_ascii_uppercase()));
            variants[i].push(letter);
        }
    }
    variants
}

#[cfg(test)]
#[test]
fn case_sensitive_pickers_include_stock_and_mixed_case_extensions() {
    for ext in ["iso", "img", "bin", "json"] {
        let names = spellings(ext);
        assert_eq!(names[0], ext);
        assert!(names.contains(&ext.to_ascii_uppercase()));
        assert!(names.iter().all(|name| name.eq_ignore_ascii_case(ext)));
    }
    assert!(spellings("iso").contains(&"Iso".into()));
    assert!(spellings("json").contains(&"JsOn".into()));
}
