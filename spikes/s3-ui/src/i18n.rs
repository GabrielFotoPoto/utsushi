//! Traductions Fluent (.ftl) embarquées. Un `FluentBundle` par langue, créé au changement de langue.
use fluent_bundle::{FluentArgs, FluentBundle, FluentResource, FluentValue};
use unic_langid::LanguageIdentifier;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lang {
    Fr,
    En,
    Ar,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Fr, Lang::En, Lang::Ar];

    pub fn from_tag(tag: &str) -> Option<Lang> {
        Self::ALL.into_iter().find(|l| l.tag() == tag)
    }
    pub fn tag(self) -> &'static str {
        match self {
            Lang::Fr => "fr",
            Lang::En => "en",
            Lang::Ar => "ar",
        }
    }
    pub fn is_rtl(self) -> bool {
        self == Lang::Ar
    }
    pub fn next(self) -> Lang {
        Self::ALL[(Self::ALL.iter().position(|l| *l == self).unwrap_or(0) + 1) % Self::ALL.len()]
    }
    fn source(self) -> &'static str {
        match self {
            Lang::Fr => include_str!("../i18n/fr.ftl"),
            Lang::En => include_str!("../i18n/en.ftl"),
            Lang::Ar => include_str!("../i18n/ar.ftl"),
        }
    }
}

/// Décimale à 1 chiffre avec le séparateur de la langue. Fait en Rust : le `NUMBER()` de fluent-bundle 0.16
/// ignore `maximumFractionDigits` et n'utilise pas la virgule (constat du spike, voir le test).
pub fn decimal(lang: Lang, v: f64) -> String {
    let s = format!("{v:.1}");
    if lang == Lang::En {
        s
    } else {
        s.replace('.', if lang == Lang::Ar { "٫" } else { "," })
    }
}

pub struct Localizer(FluentBundle<FluentResource>);

impl Localizer {
    pub fn new(lang: Lang) -> Localizer {
        let id: LanguageIdentifier = lang.tag().parse().expect("étiquette de langue valide");
        let mut bundle = FluentBundle::new(vec![id]);
        bundle.add_builtins().expect("fonctions NUMBER et DATETIME");
        bundle.set_use_isolating(false); // les marques d'isolation Unicode gênent les lecteurs d'écran en test
        let res = FluentResource::try_new(lang.source().to_owned()).expect(".ftl valide");
        bundle.add_resource(res).expect("identifiants uniques");
        Localizer(bundle)
    }

    /// Message traduit ; un identifiant absent est visible (jamais de texte vide silencieux).
    pub fn t(&self, id: &str, args: &[(&str, FluentValue)]) -> String {
        let Some(pattern) = self.0.get_message(id).and_then(|m| m.value()) else {
            return format!("[{id}]");
        };
        let mut fa = FluentArgs::new();
        for (k, v) in args {
            fa.set(*k, v.clone());
        }
        let mut errors = vec![];
        let s = self.0.format_pattern(pattern, Some(&fa), &mut errors);
        if errors.is_empty() {
            s.into_owned()
        } else {
            format!("[{id}: {errors:?}]")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(l: Lang, n: i64) -> String {
        Localizer::new(l).t("tracks-count", &[("count", n.into())])
    }

    #[test]
    fn pluriels_fluent() {
        assert_eq!(count(Lang::Fr, 0), "Aucune piste");
        assert_eq!(count(Lang::Fr, 1), "1 piste disponible");
        assert_eq!(count(Lang::Fr, 3), "3 pistes disponibles");
        assert_eq!(count(Lang::En, 1), "1 track available");
        assert_eq!(count(Lang::En, 2), "2 tracks available");
        assert_eq!(count(Lang::Ar, 2), "مساران متاحان");
        assert_eq!(count(Lang::Ar, 5), "5 مسارات متاحة");
        assert_eq!(count(Lang::Ar, 11), "11 مسارًا متاحًا");
    }

    #[test]
    fn toutes_les_langues_ont_les_memes_identifiants() {
        let ids = |l: Lang| {
            let mut v: Vec<&str> = l
                .source()
                .lines()
                .filter(|x| x.starts_with(|c: char| c.is_ascii_lowercase()))
                .filter_map(|x| x.split_once(" = ").map(|(id, _)| id))
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(ids(Lang::Fr), ids(Lang::En));
        assert_eq!(ids(Lang::Fr), ids(Lang::Ar));
    }

    #[test]
    fn identifiant_absent_visible() {
        assert_eq!(Localizer::new(Lang::En).t("nope", &[]), "[nope]");
    }

    #[test]
    fn number_fluent_ne_localise_pas() {
        // Constat : NUMBER() ignore `maximumFractionDigits` et garde le point. D'où `decimal()` en Rust.
        let l = Localizer::new(Lang::Fr);
        let mut b = FluentBundle::new(vec!["fr".parse().unwrap()]);
        b.add_builtins().unwrap();
        b.add_resource(
            FluentResource::try_new("n = { NUMBER($v, maximumFractionDigits: 1) }".into()).unwrap(),
        )
        .unwrap();
        let mut args = FluentArgs::new();
        args.set("v", 4.25);
        let m = b.get_message("n").unwrap();
        let brut = b
            .format_pattern(m.value().unwrap(), Some(&args), &mut vec![])
            .into_owned();
        assert_eq!(
            brut, "4.25",
            "si ce test échoue, fluent-bundle localise enfin les nombres : retirer `decimal`"
        );
        assert_eq!(decimal(Lang::Fr, 4.5), "4,5");
        assert!(l
            .t(
                "bitrate",
                &[
                    ("video", decimal(Lang::Fr, 4.5).into()),
                    ("audio", 640.into())
                ]
            )
            .contains("4,5 Mb/s"));
    }
}
