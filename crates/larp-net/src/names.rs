//! Names nobody should have to read: slurs, sexual and hateful words. A
//! player's game will not save one (`sixm`'s name prompt) and a server will
//! not let one in, as either would any other name it refuses.
//!
//! Names are short (3–16 letters, digits, spaces, `_` and `-`), so a word is
//! looked for in the name with its separators taken out, digits read as the
//! letters they stand for (`5h1t`), and letters typed more than once read
//! once (`fuuuck`). Words that are often part of harmless ones (`cock` in
//! *peacock*, `rape` in *grape*) count only standing alone. Nothing like this
//! catches everything; it keeps the obvious out.

/// Why a server refuses such a name. It starts as other refusals of a
/// name do, so a player's game asks for another.
pub const REFUSED: &str = "Character name required: that name is not allowed. Choose another.";

/// Found anywhere in the name.
const ANYWHERE: &[&str] = &[
    "fuck", "fvck", "phuck", "motherf", "shit", "cunt", "nigger", "nigga", "nlgger", "faggot",
    "bitch", "biatch", "whore", "slut", "wank", "twat", "pussy", "penis", "vagina", "porn",
    "dildo", "hitler", "retard", "jizz", "asshole", "ashole", "arsehole", "cocksuck", "blowjob",
    "handjob", "cumshot", "rapist", "pedo", "paedo", "molest", "incest", "siegheil", "gestapo",
    "tranny", "shemale", "bollock", "bastard",
];

/// Found only as a word of their own (split at spaces, `_`, `-`, or where
/// a capital starts one).
const ALONE: &[&str] = &[
    "fuk", "fuq", "fck", "ass", "arse", "rape", "raped", "raper", "cock", "dick", "anal", "anus",
    "cum", "tit", "tits", "boob", "boobs", "sex", "nazi", "fag", "homo", "spic", "chink", "kike",
    "gook", "coon", "wop", "nig", "niga", "hoe", "thot", "nude", "nudes", "milf", "kkk",
];

/// Harmless words an [`ANYWHERE`] word is part of.
const HARMLESS: &[&str] = &[
    "scunthorpe",
    "snigger",
    "niggle",
    "shitake",
    "shiitake",
    "yoshit",
    "toshit",
    "hoshit",
    "nigeria",
    "therapist",
    "penistone",
    "swank",
    "pedometer",
    "torpedo",
    "speedo",
    "pedal",
    "pedant",
    "pedestal",
    "pedestrian",
    "pediatric",
    "encyclopedia",
    "expedo",
];

/// A word read with each run of one letter as one letter is still the word
/// looked for: always where it has no doubled letters, and where it is
/// long enough not to be another word.
fn singly(bad: &str) -> Option<String> {
    let single = once(bad);
    (single == bad || single.len() >= 5).then_some(single)
}

/// What a character stands for, when written for one: digits and symbols
/// for letters.
fn letter(c: char) -> Option<char> {
    Some(match c.to_ascii_lowercase() {
        '0' => 'o',
        '1' | '!' | '|' => 'i',
        '3' => 'e',
        '4' | '@' => 'a',
        '5' | '$' => 's',
        '7' | '+' => 't',
        '8' => 'b',
        '9' => 'g',
        c if c.is_ascii_alphabetic() => c,
        _ => return None,
    })
}

/// The name's letters, separators gone.
fn letters(name: &str) -> String {
    name.chars().filter_map(letter).collect()
}

/// As [`letters`], each run of one letter read once.
fn once(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

/// The name's words: split at anything not a letter or digit, and where a
/// capital follows a small letter (`BigDick` is `big`, `dick`).
fn words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut last_small = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            words.push(std::mem::take(&mut word));
            last_small = false;
            continue;
        }
        if c.is_ascii_uppercase() && last_small {
            words.push(std::mem::take(&mut word));
        }
        last_small = c.is_ascii_lowercase();
        word.push(c);
    }
    words.push(word);
    words
        .into_iter()
        .map(|w| letters(&w))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether `name` holds a word no name should, as written or with the
/// starts of two words swapped (`Nay Gigger`).
pub fn offensive(name: &str) -> bool {
    if plain(name) {
        return true;
    }
    let words = words(name);
    words.windows(2).enumerate().any(|(at, pair)| {
        swaps(&pair[0], &pair[1]).into_iter().any(|(a, b)| {
            let mut swapped = words.clone();
            swapped[at] = a;
            swapped[at + 1] = b;
            anywhere(&swapped.join(" "))
        })
    })
}

/// Two words with their first letters swapped, and with the consonants
/// before their first vowels swapped (`Shy Fit`, `Fy Shit`).
fn swaps(a: &str, b: &str) -> Vec<(String, String)> {
    let split = |w: &str, at: usize| (w[..at].to_owned(), w[at..].to_owned());
    let onset = |w: &str| w.find(|c| "aeiouy".contains(c)).unwrap_or(w.len()).max(1);
    let mut out = Vec::new();
    for (i, j) in [(1, 1), (onset(a), onset(b))] {
        if i <= a.len() && j <= b.len() {
            let ((a1, a2), (b1, b2)) = (split(a, i), split(b, j));
            if a1 != b1 {
                out.push((b1.clone() + &a2, a1 + &b2));
            }
        }
    }
    out
}

/// Whether a word of [`ANYWHERE`] is in `name`.
fn anywhere(name: &str) -> bool {
    let all = letters(name);
    let single = once(&all);
    let clear = |s: &str| {
        let mut s = s.to_owned();
        for word in HARMLESS {
            s = s.replace(word, " ");
            s = s.replace(&once(word), " ");
        }
        s
    };
    let (all, single) = (clear(&all), clear(&single));
    ANYWHERE
        .iter()
        .any(|bad| all.contains(bad) || singly(bad).is_some_and(|b| single.contains(&b)))
}

/// Whether `name`, as written, holds a word no name should.
fn plain(name: &str) -> bool {
    if anywhere(name) {
        return true;
    }
    words(name).iter().any(|word| {
        let single = once(word);
        ALONE.iter().any(|bad| {
            word == bad
                || word.strip_suffix('s') == Some(bad)
                || (once(bad) == *bad && single == *bad)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_disguised_words_are_caught() {
        for name in [
            "fuck",
            "FuckYou",
            "f_u_c_k",
            "fuuuuck",
            "Sh1tHead",
            "5hit",
            "n1gg3r",
            "Big Dick",
            "BigDick",
            "dick-99",
            "xX-rape-Xx",
            "Hitler99",
            "a55hole",
            "CUNT",
            "ass",
            "Nazis",
            "diiick",
            "fuk",
            "Niiigger",
            "KKK",
            "Nay Gigger",
            "nay_gigger",
            "NayGigger",
            "N4y G1gg3r",
            "Hat Bitch",
            "Cool Runt",
        ] {
            assert!(offensive(name), "{name} let through");
        }
    }

    #[test]
    fn ordinary_names_are_left_alone() {
        for name in [
            "Andy",
            "Scunthorpe",
            "Peacock",
            "Hancock",
            "Dickens",
            "grape juice",
            "Assassin",
            "Classic",
            "Bass Player",
            "Therapist",
            "Cumberland",
            "Analyst",
            "Titan",
            "Sussex",
            "Nigel",
            "Shiitake",
            "Torpedo",
            "Cocktail",
            "Japan",
            "Mike_92",
            "Night Rider",
            "Essex",
            "Bob",
            "Bobs",
            "As Is",
            "Fukuda",
            "Yoshitaka",
            "Swanky",
            "Penistone",
            "Pedro",
            "Nigeria",
            "Nick Gigs",
            "Gay Pride",
            "Sun Cut",
            "Big Ben",
            "Hot Rod",
            "Fast Car",
        ] {
            assert!(!offensive(name), "{name} refused");
        }
    }
}
