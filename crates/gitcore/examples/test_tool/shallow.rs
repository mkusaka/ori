//! Functions of shallow.c that fetching, pushing and pruning are made of.

use crate::objects::open;
use gitcore::commit::{CommitList, list_iter};
use gitcore::hex::get_oid_hex;
use gitcore::lockfile::LockFile;
use gitcore::object::{ObjectArray, add_object_array};
use gitcore::oid_array::OidArray;
use gitcore::repository::Repository;
use gitcore::shallow::*;
use gitcore::usage::b;
use gitcore::write_or_die::write_or_die;
use gitcore::{die, printf, stdio};

fn oids(r: &'static Repository, args: &[Vec<u8>]) -> OidArray {
    let mut out = OidArray::default();
    args.iter().for_each(|arg| out.append(get_oid_hex(arg, r.hash_algo()).unwrap()));
    out
}

fn objects(r: &'static Repository, args: &[Vec<u8>]) -> ObjectArray {
    let mut out = ObjectArray::new();
    oids(r, args).oid.iter().for_each(|oid| add_object_array(r.parse_object(oid).unwrap(), None, &mut out));
    out
}

/// What upload-pack's send_shallow() sends: a commit that was cut off on a long way
/// to it may have turned out to be nearer.
fn show_shallow(found: CommitList) {
    for c in list_iter(found) {
        assert!(c.object.has(1 << 16));
        if !c.object.has(1 << 17) {
            printf!("shallow {}\n", c.object.oid);
        }
    }
}

/// `depth <depth> <head>...`: the commits that a clone of this depth cuts off.
/// `deepen <by> <shallow> <head>...`: the same relative to an existing one.
/// `write [<extra>...]`: the ways to pass the shallow commits on.
/// `prune (all | show | quick)`
/// `assign <nr of shallow commits> <shallow commit>... <new ref>...`
pub fn cmd_shallow(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    is_repository_shallow(r);
    let number = |arg: &[u8]| std::str::from_utf8(arg).unwrap().parse::<i32>().unwrap();
    match args[1].as_slice() {
        b"depth" => {
            let found = get_shallow_commits(&objects(r, &args[3..]), None, false, number(&args[2]), 1 << 16, 1 << 17);
            show_shallow(found);
        }
        b"deepen" => {
            let (shallows, heads) = (objects(r, &args[3..4]), objects(r, &args[4..]));
            printf!("depth {}\n", get_shallows_depth(&heads, &shallows));
            let found = get_shallow_commits(&heads, Some(&shallows), true, number(&args[2]), 1 << 16, 1 << 17);
            show_shallow(found);
        }
        b"write" => {
            let extra = oids(r, &args[2..]);
            let mut packets = Vec::new();
            write_shallow_commits(&mut packets, true, None);
            stdio::puts(packets);
            stdio::stdout().flush();
            advertise_shallow_grafts(1);
            write_or_die(1, b"\n");
            let mut lock = LockFile::default();
            for path in [setup_temporary_shallow(Some(&extra)), setup_alternate_shallow(&mut lock, Some(&extra))] {
                printf!("{} {}\n", path.is_empty(), b(path.rsplit(|&c| c == b'/').next().unwrap()));
                if !path.is_empty() {
                    printf!("{}", b(&std::fs::read(std::str::from_utf8(&path).unwrap()).unwrap()));
                }
            }
            rollback_shallow_file(r, &mut lock);
        }
        b"prune" => prune_shallow(match args[2].as_slice() {
            b"show" => PRUNE_SHOW_ONLY,
            b"quick" => PRUNE_QUICK,
            _ => 0,
        }),
        b"assign" => {
            let split = 3 + number(&args[2]) as usize;
            let (shallow, refs) = (oids(r, &args[3..split]), oids(r, &args[split..]));
            let len = shallow.len();
            let mut info = ShallowInfo::new(Some(shallow));
            printf!("ours {:?}\ntheirs {:?}\n", info.ours, info.theirs);
            remove_nonexistent_theirs_shallow(&mut info);
            info.refs = refs;
            let mut used = vec![Some(Vec::new()); len];
            assign_shallow_commits_to_refs(&mut info, Some(&mut used), None);
            for (i, used) in used.iter().enumerate() {
                let refs =
                    |used: &Vec<u32>| (0..info.refs.len()).filter(|n| used[n / 32] >> (n % 32) & 1 != 0).collect();
                let refs: Option<Vec<usize>> = used.as_ref().map(refs);
                printf!("used {} {:?}\n", i, refs);
            }
            info.need_reachability_test = vec![true; len];
            info.reachable = vec![false; len];
            for i in info.ours.clone() {
                let reachable = delayed_reachability_test(&mut info, i);
                assert_eq!(delayed_reachability_test(&mut info, i), reachable);
                printf!("reachable {} {}\n", i, reachable);
            }
            let mut status = vec![7; info.refs.len()];
            assign_shallow_commits_to_refs(&mut info, None, Some(&mut status));
            printf!("ours {:?}\ntheirs {:?}\nstatus {:?}\n", info.ours, info.theirs, status);
        }
        _ => die!("usage: shallow (depth | deepen | write | prune | assign) <arguments>"),
    }
    0
}
