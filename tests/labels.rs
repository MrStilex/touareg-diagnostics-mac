use std::path::Path;
use vcds_cli::labels::TextLabels;

#[test]
fn redirects_match_exact_normalized_parts_and_ignore_legacy_comments() {
    let labels = TextLabels::parse(Path::new("test.lbl"), b"; legacy \xff\r\nREDIRECT,demo.clb,4G0-907-311-G ; note\xff\r\nREDIRECT,other.clb,4G0-907-311\n").unwrap();
    let matched = labels.matching("4g0 907 311g ").unwrap();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].target, "demo.clb");
    assert_eq!(matched[0].line, 2);
    assert!(labels.matching("4G0907311GA").unwrap().is_empty());
}
#[test]
fn unknown_directives_and_wildcards_do_not_become_requests_or_matches() {
    let labels = TextLabels::parse(Path::new("test.lbl"), b"REDIRECT,demo.clb,DEMO-PART-NUMBER\nREDIRECT,all.clb,*\nWRITE,2e,1234\n001,1,Temperature\n").unwrap();
    assert_eq!(labels.redirects.len(), 1);
    assert_eq!(labels.unsupported_lines, 3);
    assert_eq!(
        labels.matching("DEMO-PART-NUMBER").unwrap()[0].target,
        "demo.clb"
    );
}
#[test]
fn conflicting_rules_are_preserved_for_ambiguity_reporting() {
    let labels = TextLabels::parse(
        Path::new("test.lbl"),
        b"REDIRECT,a.clb,PART1\nREDIRECT,b.clb,PART1\n",
    )
    .unwrap();
    assert_eq!(labels.matching("PART1").unwrap().len(), 2);
    assert!(TextLabels::parse(Path::new("bad.clb"), &[0, 0xff, 0x10]).is_err());
}
