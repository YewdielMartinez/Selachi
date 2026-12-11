//! Copy of the "¿Qué construimos?" screen that needs no agent: the greeting by the hour and the
//! starter chips (the built-in prompt templates) that fill the composer, never send by itself.

/// The greeting for a local hour of the day (`0..=23`).
pub fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Buenos días",
        12..=19 => "Buenas tardes",
        _ => "Buenas noches",
    }
}

/// Up to four suggestions as `(chip label, prompt it puts in the composer)`.
///
/// Only with a project: a draft without one cannot start a thread. A previous thread of the same
/// project comes first, because continuing is the likeliest next step; the rest are the built-in
/// "Plantillas" (their chip text is an invisible marker that opens the placeholder form).
pub fn suggestions(
    has_project: bool,
    has_previous_thread: bool,
) -> Vec<(&'static str, &'static str)> {
    if !has_project {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(4);
    if has_previous_thread {
        out.push((
            "Continúa la última tarea",
            "Continúa donde lo dejamos en la última tarea.",
        ));
    }
    out.extend(crate::templates::starter_chips());
    out.truncate(4);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_follows_the_hour_of_day() {
        assert_eq!(greeting(0), "Buenas noches");
        assert_eq!(greeting(4), "Buenas noches");
        assert_eq!(greeting(5), "Buenos días");
        assert_eq!(greeting(11), "Buenos días");
        assert_eq!(greeting(12), "Buenas tardes");
        assert_eq!(greeting(19), "Buenas tardes");
        assert_eq!(greeting(20), "Buenas noches");
        assert_eq!(greeting(23), "Buenas noches");
    }

    #[test]
    fn no_suggestions_without_a_project() {
        assert!(suggestions(false, false).is_empty());
        assert!(suggestions(false, true).is_empty());
    }

    #[test]
    fn a_project_starts_with_four_templates() {
        let s = suggestions(true, false);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].0, "Arreglar un bug");
        assert!(s.iter().all(|(label, chip)| {
            !label.is_empty() && crate::templates::template_for_chip(chip).is_some()
        }));
    }

    #[test]
    fn a_previous_thread_adds_continue_first_and_the_list_stays_at_four() {
        let s = suggestions(true, true);
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].0, "Continúa la última tarea");
        assert_eq!(s[1].0, "Arreglar un bug");
        assert!(
            s.iter()
                .all(|(label, prompt)| !label.is_empty() && !prompt.is_empty())
        );
    }
}
