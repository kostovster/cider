use crate::subtitles::translate::cast::Cast;
use crate::subtitles::translate::scripted;

use super::Script;

#[test]
fn the_english_itself_needs_no_model() {
    let script = Script::new(
        scripted::rows(&[
            "[Mara] When the lamp",
            "went out,\nwe slept.",
            "[thunder]",
            "- Who?\n- Tom, and the captain, and all of the others.",
        ]),
        Cast::new(Vec::new()),
    );
    assert_eq!(3, script.lines());
    assert_eq!(
        "1\n00:00:00,000 --> 00:00:02,920\nWhen the lamp\n\n\
         2\n00:00:03,000 --> 00:00:07,000\nwent out, we slept.\n\n\
         3\n00:00:09,000 --> 00:00:13,000\n- Who?\n- Tom, and the captain, and all of the \
         others.\n",
        script.english(),
    );
}
