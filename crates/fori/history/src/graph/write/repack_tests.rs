use super::{Generation, Graph, HashKind, Id, Layer, Plan, Row};
use crate::graph::{Image, pages::Pages, search_tests::GETS};
use fori_core::{Sha1, Sha256};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn chain<H: HashKind>(base: Option<&Graph<H>>, count: usize, corrected: bool) -> Test<Vec<u8>> {
    let start = base.map_or(0, |g| g.commit_ids().count());
    let mut edges = Vec::new();
    let mut rows = Vec::new();
    for i in start..start + count {
        let mut bytes = H::Bytes::default();
        bytes.as_mut().last_chunk_mut::<4>().ok_or("id")?.copy_from_slice(&(i as u32 + 1).to_be_bytes());
        let first = edges.len();
        if i != 0 {
            edges.push(i as u32 - 1);
        }
        rows.push(Row {
            id: Id::from_bytes(bytes.as_ref()).ok_or("width")?,
            tree: Id::null(),
            time: 100,
            generation: Generation { level: i as u32 + 1, date: 100 + i as u64 },
            parents: first..edges.len(),
            position: i as u32,
        });
    }
    let plan = Plan { base, start, rows, edges, order: (0..count).collect() };
    Ok(plan.encode(corrected, None)?.bytes)
}

#[test]
fn repack_reads_each_child_and_parent_record_once() -> Test {
    fn check<H: HashKind>() -> Test {
        for corrected in [false, true] {
            let graph = Graph::<H>::parse(chain::<H>(None, 129, corrected)?).ok_or("chain")?;
            GETS.set(0);
            graph.check_repack_generations().ok_or("valid chain")?;
            let views = GETS.get();
            eprintln!("{} corrected={corrected}: 129 rows, 128 parents, {views} views", H::FORMAT.name());
            assert_eq!(views, if corrected { 514 } else { 257 });
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn paged_generation_projection_reuses_the_validated_row() -> Test {
    let bytes = chain::<Sha256>(None, 3, true)?;
    let layer = Layer::<Sha256>::load(Image::Paged(Pages::Compact(bytes.into_boxed_slice())), &[]).ok_or("layer")?;
    for corrected in [false, true] {
        GETS.set(0);
        let parent = layer.parent_generation(2, corrected).ok_or("parent")?;
        assert_eq!(parent.level, 3);
        assert_eq!(parent.date, if corrected { 102 } else { 100 });
        assert_eq!(GETS.get(), if corrected { 2 } else { 1 });
    }
    Ok(())
}

fn change(bytes: &mut [u8], offset: usize, value: u32) -> Test {
    bytes.get_mut(offset..offset + 4).ok_or("word")?.copy_from_slice(&value.to_be_bytes());
    Ok(())
}

#[test]
fn corrected_dates_never_replace_the_level_check_across_layers() -> Test {
    for lower in [false, true] {
        for upper in [false, true] {
            let base = chain::<Sha1>(None, 3, lower)?;
            let bottom = Graph::<Sha1>::parse(base.clone()).ok_or("base")?;
            let top = chain(Some(&bottom), 3, upper)?;
            let valid = |bytes: Vec<u8>| -> Test<bool> {
                let first = Layer::<Sha1>::parse(base.clone(), &[]).ok_or("bottom")?;
                let second = Layer::parse(bytes, std::slice::from_ref(&first)).ok_or("top")?;
                let graph = Graph::from_layers(vec![first, second]).ok_or("chain")?;
                assert_eq!(graph.corrected, lower && upper);
                Ok(graph.check_repack_generations().is_some())
            };
            assert!(valid(top.clone())?);
            let layer = Layer::parse(top.clone(), &bottom.layers).ok_or("layer")?;
            for level in [0, 1, 3, 4, 5, (1 << 30) - 1] {
                let mut bytes = top.clone();
                change(&mut bytes, layer.chunks.data.start + Sha1::LEN + 8, level << 2)?;
                assert_eq!(valid(bytes)?, level == 4);
            }
            if upper {
                for delta in [0, 1, 2, 3, 4, 5] {
                    let mut bytes = top.clone();
                    change(&mut bytes, layer.chunks.dates.start, delta)?;
                    assert_eq!(valid(bytes)?, !lower || delta == 3);
                }
            }
        }
    }
    Ok(())
}
