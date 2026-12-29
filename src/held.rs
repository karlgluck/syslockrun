//! What a run tells its command it holds, so that a run started inside another does not
//! wait for a resource its parent already has.
//!
//! The list travels in an environment variable as `machine:share,ubt:alone`. It is a
//! convenience and not a guard: anyone can set it by hand.

use crate::lock::{Mode, Want, normalize_name};

pub const VARIABLE: &str = "SYSLOCKRUN_HELD";

/// Reads the list, leaving out anything that is not `name:alone` or `name:share`.
pub fn parse(text: &str) -> Vec<Want> {
    let mut wants: Vec<Want> = Vec::new();
    for item in text.split(',') {
        let Some((name, mode)) = item.trim().rsplit_once(':') else {
            continue;
        };
        let mode = match mode {
            "alone" => Mode::Alone,
            "share" => Mode::Share,
            _ => continue,
        };
        let Ok(name) = normalize_name(name) else {
            continue;
        };
        wants.push(Want { name, mode });
    }
    merge(&wants, &[])
}

pub fn format(held: &[Want]) -> String {
    let items: Vec<String> = held
        .iter()
        .map(|w| format!("{}:{}", w.name, w.mode))
        .collect();
    items.join(",")
}

/// What is still to take when `inherited` is already held by a parent run.
///
/// A resource the parent only shares cannot be taken alone from inside it: the run would
/// wait for its own parent to let go.
pub fn still_to_take(inherited: &[Want], wants: Vec<Want>) -> Result<Vec<Want>, String> {
    let mut left = Vec::new();
    for want in wants {
        match inherited.iter().find(|held| held.name == want.name) {
            None => left.push(want),
            Some(held) if held.mode == Mode::Alone || want.mode == Mode::Share => {}
            Some(_) => {
                return Err(format!(
                    "'{name}' is shared by the run this one was started from, so it cannot be \
                     taken alone here: it would wait for itself. Take '{name}' alone in the \
                     outer run instead",
                    name = want.name
                ));
            }
        }
    }
    Ok(left)
}

/// Everything held after `taken` is added to `inherited`, in name order.
pub fn merge(inherited: &[Want], taken: &[Want]) -> Vec<Want> {
    let mut all: Vec<Want> = Vec::new();
    for want in inherited.iter().chain(taken) {
        match all.iter_mut().find(|held| held.name == want.name) {
            Some(held) if want.mode == Mode::Alone => held.mode = Mode::Alone,
            Some(_) => {}
            None => all.push(want.clone()),
        }
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(name: &str, mode: Mode) -> Want {
        Want {
            name: name.into(),
            mode,
        }
    }

    #[test]
    fn the_list_is_read_and_written_the_same_way() {
        let held = vec![want("machine", Mode::Share), want("ubt", Mode::Alone)];
        assert_eq!(format(&held), "machine:share,ubt:alone");
        assert_eq!(parse("machine:share,ubt:alone"), held);
        assert_eq!(parse(" UBT:alone , machine:share "), held);
        assert_eq!(format(&[]), "");
    }

    #[test]
    fn what_cannot_be_read_is_left_out() {
        assert!(parse("").is_empty());
        assert_eq!(
            parse("a:alone,b,c:owned,:share,bad name:alone,,d:share"),
            vec![want("a", Mode::Alone), want("d", Mode::Share)]
        );
        // Named twice: alone wins.
        assert_eq!(parse("a:share,a:alone"), vec![want("a", Mode::Alone)]);
    }

    #[test]
    fn what_the_parent_holds_is_not_taken_again() {
        let parent = vec![want("machine", Mode::Share), want("ubt", Mode::Alone)];
        let left = still_to_take(
            &parent,
            vec![
                want("desktop", Mode::Alone),
                want("machine", Mode::Share),
                want("ubt", Mode::Alone),
            ],
        );
        assert_eq!(left.unwrap(), vec![want("desktop", Mode::Alone)]);
        // Sharing what the parent has alone is already satisfied.
        assert!(
            still_to_take(&parent, vec![want("ubt", Mode::Share)])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn alone_inside_a_sharing_parent_is_refused() {
        let parent = vec![want("machine", Mode::Share)];
        let refused = still_to_take(&parent, vec![want("machine", Mode::Alone)]).unwrap_err();
        assert!(refused.contains("wait for itself"), "{refused}");
    }

    #[test]
    fn the_command_is_told_everything_held() {
        let parent = vec![want("machine", Mode::Share)];
        let taken = vec![want("desktop", Mode::Alone)];
        assert_eq!(
            format(&merge(&parent, &taken)),
            "desktop:alone,machine:share"
        );
    }
}
