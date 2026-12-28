#![forbid(unsafe_code)]
use fori_refs::LockTimeout;
use fori_repo::{Abbrev, Config, Policies, SafeCrlf, Scope, Source};
#[test]
fn settings() {
    let mut config = Config::default();
    config.parse(Source{scope:Scope::Local,file:Some("config".into())},b"[core]\n filesRefLockTimeout=-1\n packedRefsTimeout=0\n checkStat=minimal\n abbrev=12\n autocrlf=input\n safecrlf=warn\n eol=crlf\n[reftable]\n lockTimeout=73\n geometricFactor=4\n[filter \"Test\"]\n required\n clean=old\n clean=new\n process=run\n").unwrap();
    let p = Policies::from(&config).unwrap();
    assert_eq!(p.loose_timeout, LockTimeout::from_millis(-1).unwrap());
    assert_eq!(p.packed_timeout, LockTimeout::from_millis(0).unwrap());
    assert_eq!(p.table_timeout, LockTimeout::from_millis(73).unwrap());
    assert_eq!(p.geometric_factor, 4);
    assert!(!p.stat.check_stat);
    assert_eq!(p.abbrev, Abbrev::Length(12));
    let c = &p.conversion;
    assert!(c.input && !c.crlf && !c.auto);
    assert_eq!(c.safe, SafeCrlf::Warn);
    assert!(c.driver(b"test").is_none());
    let driver = c.driver(b"Test").unwrap();
    assert!(driver.required);
    assert_eq!(driver.clean.as_deref(), Some(b"new".as_slice()));
    assert_eq!(driver.process.as_deref(), Some(b"run".as_slice()));
}
