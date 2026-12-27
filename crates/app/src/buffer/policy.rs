//! What the Buffer's limits say has to go: whole segments, from the oldest end of the oldest Recording.

/// One 3 s segment of a Recording: the six streams' chunks of one number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub ms: u64,
    pub bytes: u64,
}

/// A Recording's footage, oldest segment first.
#[derive(Clone, Debug)]
pub struct Footage {
    pub segments: Vec<Segment>,
    /// The newest segments that stay whatever the limits say: the running Recording's last ones.
    pub keep: usize,
    /// Its files are on the root's disk, so deleting them helps the free-space floor.
    pub on_disk: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub ms: u64,
    pub bytes: u64,
}

/// The disk the root is on.
#[derive(Clone, Copy, Debug)]
pub struct Disk {
    pub free: u64,
    /// The least that stays free.
    pub floor: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// How many segments go from the start of each Recording.
    pub cut: Vec<usize>,
    /// The free-space floor took footage the limits would have kept.
    pub floor: bool,
    /// What the disk still lacks to the floor with all that may go gone.
    pub short: u64,
}

/// Recordings come oldest first. The limits count footage, never age.
pub fn plan(recordings: &[Footage], limits: Limits, disk: Option<Disk>) -> Plan {
    let mut plan = Plan { cut: vec![0; recordings.len()], ..Plan::default() };
    let all = recordings.iter().flat_map(|r| &r.segments);
    let (mut ms, mut bytes) = all.fold((0, 0), |(ms, bytes), s| (ms + s.ms, bytes + s.bytes));
    let mut freed = 0;
    for (i, recording) in recordings.iter().enumerate() {
        for segment in &recording.segments[..recording.segments.len().saturating_sub(recording.keep)] {
            if ms <= limits.ms && bytes <= limits.bytes {
                break;
            }
            plan.cut[i] += 1;
            ms -= segment.ms;
            bytes -= segment.bytes;
            freed += if recording.on_disk { segment.bytes } else { 0 };
        }
    }
    let Some(disk) = disk else { return plan };
    let missing = |freed: u64| disk.floor.saturating_sub(disk.free.saturating_add(freed));
    for (i, recording) in recordings.iter().enumerate() {
        if !recording.on_disk {
            continue;
        }
        for segment in &recording.segments[plan.cut[i]..recording.segments.len().saturating_sub(recording.keep)] {
            if missing(freed) == 0 {
                break;
            }
            plan.cut[i] += 1;
            plan.floor = true;
            freed += segment.bytes;
        }
    }
    plan.short = missing(freed);
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finished Recording of `n` segments of 3 s and 10 bytes.
    fn recording(n: usize) -> Footage {
        Footage { segments: vec![Segment { ms: 3000, bytes: 10 }; n], keep: 0, on_disk: true }
    }

    fn limits(ms: u64, bytes: u64) -> Limits {
        Limits { ms, bytes }
    }

    const NONE: Limits = Limits { ms: u64::MAX, bytes: u64::MAX };

    #[test]
    fn nothing_goes_within_the_limits() {
        let p = plan(&[recording(2), recording(3)], limits(15_000, 50), None);
        assert_eq!((p.cut, p.floor, p.short), (vec![0, 0], false, 0));
    }

    #[test]
    fn the_length_limit_takes_the_oldest_segments_across_recordings() {
        let p = plan(&[recording(2), recording(3), recording(4)], limits(15_000, u64::MAX), None);
        assert_eq!(p.cut, [2, 2, 0]);
    }

    #[test]
    fn the_size_limit_takes_them_too_and_the_tighter_limit_wins() {
        let r = [recording(3), recording(3)];
        assert_eq!(plan(&r, limits(u64::MAX, 35), None).cut, [3, 0]);
        assert_eq!(plan(&r, limits(15_000, 35), None).cut, [3, 0]);
        assert_eq!(plan(&r, limits(6000, 35), None).cut, [3, 1]);
    }

    #[test]
    fn a_lowered_limit_takes_all_that_is_over_at_once() {
        let r = [recording(5), recording(5)];
        assert_eq!(plan(&r, limits(30_000, u64::MAX), None).cut, [0, 0]);
        assert_eq!(plan(&r, limits(9000, u64::MAX), None).cut, [5, 2]);
    }

    #[test]
    fn the_running_recordings_newest_segments_stay() {
        let running = Footage { keep: 2, ..recording(4) };
        let p = plan(&[recording(1), running], limits(0, 0), None);
        assert_eq!(p.cut, [1, 2]);
    }

    #[test]
    fn the_floor_takes_footage_the_limits_would_keep() {
        let disk = Some(Disk { free: 75, floor: 100 });
        let p = plan(&[recording(2), recording(3)], NONE, disk);
        assert_eq!((p.cut, p.floor, p.short), (vec![2, 1], true, 0));
    }

    #[test]
    fn what_the_limits_delete_counts_for_the_floor() {
        let disk = Some(Disk { free: 80, floor: 100 });
        let p = plan(&[recording(5)], limits(9000, u64::MAX), disk);
        assert_eq!((p.cut, p.floor, p.short), (vec![2], false, 0));
    }

    #[test]
    fn with_nothing_left_to_trim_the_disk_stays_short() {
        let disk = Some(Disk { free: 40, floor: 100 });
        let running = Footage { keep: 2, ..recording(3) };
        let p = plan(&[recording(2), running], NONE, disk);
        assert_eq!((p.cut, p.floor, p.short), (vec![2, 1], true, 30));
    }

    #[test]
    fn footage_on_another_disk_doesnt_help_the_floor() {
        let away = Footage { on_disk: false, ..recording(3) };
        let disk = Some(Disk { free: 90, floor: 100 });
        let p = plan(&[away, recording(3)], NONE, disk);
        assert_eq!((p.cut, p.short), (vec![0, 1], 0));
    }
}
