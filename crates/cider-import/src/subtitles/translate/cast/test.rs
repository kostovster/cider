use cider_core::{CastMember, Sex};

use super::Cast;

#[test]
fn a_name_is_cut_at_its_remarks_and_kept_once() {
    let cast = Cast::new(
        [
            ("Mara Vale (voice)", Some(Sex::Woman)),
            ("Tom / The Stranger (young)", Some(Sex::Man)),
            ("Mara Vale", None),
            (" Keeper ", None),
            ("Boatman > Pilot", None),
            ("Boatman|Pilot", None),
            ("(uncredited)", None),
            ("", None),
        ]
        .map(member)
        .to_vec(),
    );
    assert_eq!(
        "The characters: Mara Vale (woman), Tom (man), Keeper (?).\n",
        cast.introduced(),
    );
    assert_eq!(Some(Sex::Woman), cast.sex_of("Mara Vale"));
    assert_eq!(
        cast,
        serde_json::from_str(&serde_json::to_string(&cast).expect("a cast serializes"))
            .expect("a cast deserializes"),
    );
}

#[test]
fn a_narrator_and_an_actor_as_himself_are_no_people() {
    let cast = Cast::new(
        [
            "Self",
            "Self (archive footage)",
            "Self - Historian",
            "Himself",
            "Herself",
            "Themselves",
            "Narrator (voice)",
            "Selfridge",
        ]
        .map(|name| member((name, None)))
        .to_vec(),
    );
    assert_eq!(vec!["Selfridge"], cast.names().collect::<Vec<_>>());
}

#[test]
fn forty_names_stay_in_billing_order() {
    let names: Vec<String> = (1..=41).map(|number| format!("Sailor {number}")).collect();
    let cast = Cast::new(names.iter().map(|name| member((name, None))).collect());
    assert_eq!(names[..40], cast.names().collect::<Vec<_>>());
}

#[test]
fn one_person_is_no_dialogue() {
    for (names, is_dialogue) in [
        (&[][..], false),
        (&["Mara"], false),
        (&["Mara", "Mara (young)", "Narrator"], false),
        (&["Mara", "Tom"], true),
    ] {
        let members = names.iter().map(|name| member((name, None))).collect();
        assert_eq!(is_dialogue, Cast::new(members).is_dialogue(), "{names:?}");
    }
}

fn member((name, sex): (&str, Option<Sex>)) -> CastMember {
    CastMember {
        name: name.to_owned(),
        sex,
    }
}
