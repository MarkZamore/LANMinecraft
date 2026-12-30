/// Both consumers need the first release number. The history itself is
/// downloaded and cached by the launcher, and never linked into the PE.
pub fn number() -> u16 {
    const FILE: &str = "../../../Program/Changelog.md";
    println!("cargo:rerun-if-changed={FILE}");
    let value = std::fs::read_to_string(FILE)
        .expect("Не удалось прочитать историю выпусков")
        .lines()
        .find_map(|line| line.trim_start_matches('\u{feff}').strip_prefix("## "))
        .expect("Отсутствует номер выпуска")
        .trim()
        .parse::<u16>()
        .expect("Некорректный номер выпуска");
    assert!(value > 0);
    println!("cargo:rustc-env=LAUNCHER_RELEASE={value}");
    value
}
