//! Free books about programming that their authors publish on GitHub. Chosen by
//! hand: much else there is a copy of a book that's for sale, or has no
//! finished file. Each has a free licence, noted beside it.

use livre_core::FreeBook;

use crate::covers;

/// Free books are told apart by number: these come between Project
/// Gutenberg's and the textbooks (`livre_core::FIRST_TEXTBOOK`).
const FIRST: u32 = 900_000_000;
/// The shelf "Code and Computers".
pub const SHELF: [u32; 6] = [
    FIRST + 1,
    FIRST + 2,
    FIRST + 3,
    FIRST + 4,
    FIRST + 5,
    FIRST + 6,
];

pub struct CodeBook {
    pub id: u32,
    pub title: &'static str,
    pub author: &'static str,
    /// Other words that find it.
    about: &'static str,
    repo: &'static str,
    /// Its name in a release; `{v}` is the release's version.
    file: &'static str,
    /// A release that has it, should a newer one name it differently.
    known: &'static str,
    /// About its size.
    pub bytes: u64,
    /// `None`: theirs is only a title page, ours looks better.
    pub cover: Option<&'static [u8]>,
}

const BOOKS: [CodeBook; 6] = [
    // CC BY-NC-SA 3.0
    CodeBook {
        id: SHELF[0],
        title: "Pro Git",
        author: "Scott Chacon and Ben Straub",
        about: "code programming version control github",
        repo: "progit/progit2",
        file: "progit.epub",
        known: "2.1.450",
        bytes: 13_986_361,
        cover: Some(include_bytes!("../../../assets/covers/pro-git.jpg")),
    },
    // CC BY-NC-SA 4.0
    CodeBook {
        id: SHELF[1],
        title: "Hello Algo",
        author: "Yudong Jin",
        about: "code programming python data structures algorithms",
        repo: "krahets/hello-algo",
        file: "hello-algo_{v}_en_python.epub",
        known: "1.3.0",
        bytes: 13_669_506,
        cover: Some(include_bytes!("../../../assets/covers/hello-algo.jpg")),
    },
    // CC BY-SA 4.0
    CodeBook {
        id: SHELF[2],
        title: "A Byte of Python",
        author: "Swaroop C H",
        about: "code programming beginners",
        repo: "swaroopch/byte-of-python",
        file: "byte-of-python.epub",
        known: "v84f4dd8d6f09836fa58226eaafe922b8a7baabc6",
        bytes: 2_701_100,
        cover: None,
    },
    // CC BY-NC-SA 4.0
    CodeBook {
        id: SHELF[3],
        title: "Architectural Metapatterns",
        author: "Denys Poltorak",
        about: "code programming software architecture design systems",
        repo: "denyspoltorak/metapatterns",
        file: "Architectural.Metapatterns.epub",
        known: "v1.2.1",
        bytes: 85_638_606,
        cover: Some(include_bytes!("../../../assets/covers/metapatterns.jpg")),
    },
    // CC BY-SA 4.0
    CodeBook {
        id: SHELF[4],
        title: "Dive into Deep Learning",
        author: "Aston Zhang and others",
        about: "code programming python machine neural networks ai",
        repo: "d2l-ai/d2l-en",
        file: "d2l-en-FULL-{v}.pdf",
        known: "v1.0.3",
        bytes: 44_658_556,
        cover: None,
    },
    // CC BY-NC-SA 4.0. The PDF: its EPUB is full of MathML, which we don't draw.
    CodeBook {
        id: SHELF[5],
        title: "The Little Book of Linear Algebra",
        author: "Duc-Tam Nguyen",
        about: "maths mathematics vectors matrices",
        repo: "little-book-of/linear-algebra",
        file: "book.pdf",
        known: "v0.3.0",
        bytes: 2_457_446,
        cover: None,
    },
];

pub fn all() -> impl Iterator<Item = &'static CodeBook> {
    const { &BOOKS }.iter()
}

pub fn get(id: u32) -> Option<&'static CodeBook> {
    all().find(|b| b.id == id)
}

pub fn search(text: &str) -> impl Iterator<Item = &'static CodeBook> {
    all().filter(move |b| {
        let all = format!("{} {} {}", b.title, b.author, b.about);
        livre_core::textbooks::has_words(&all, text)
    })
}

impl CodeBook {
    pub fn to_free(&self) -> FreeBook {
        FreeBook {
            id: self.id,
            title: self.title.into(),
            author: self.author.into(),
            language: "en".into(),
        }
    }

    /// "epub" or "pdf".
    pub fn kind(&self) -> &'static str {
        self.file.rsplit('.').next().unwrap_or("epub")
    }

    fn file_of(&self, release: &str) -> String {
        let name = self.file.replace("{v}", release.trim_start_matches('v'));
        let repo = self.repo;
        format!("https://github.com/{repo}/releases/download/{release}/{name}")
    }

    /// Where the newest edition is, then one that is surely there. Asks GitHub
    /// which release is the newest.
    pub fn addresses(&self) -> Vec<String> {
        let latest = format!("https://github.com/{}/releases/latest", self.repo);
        // It sends us on to ".../releases/tag/<release>".
        let newest = covers::agent().head(&latest).call().ok();
        let newest = newest.and_then(|a| Some(a.get_url().split_once("/releases/tag/")?.1.into()));
        let releases = newest.into_iter().chain([self.known.to_string()]);
        let mut found: Vec<String> = releases.map(|r| self.file_of(&r)).collect();
        found.dedup();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_file_of_a_release() {
        let algo = get(SHELF[1]).unwrap();
        assert_eq!(
            algo.file_of("1.4.0"),
            "https://github.com/krahets/hello-algo/releases/download/1.4.0/hello-algo_1.4.0_en_python.epub"
        );
        assert!(
            get(SHELF[4])
                .unwrap()
                .file_of("v2.0")
                .ends_with("/v2.0/d2l-en-FULL-2.0.pdf")
        );
        assert_eq!(
            (algo.kind(), get(SHELF[5]).unwrap().kind()),
            ("epub", "pdf")
        );
    }

    #[test]
    fn finds_them_by_what_they_are_about() {
        let titles = |text| search(text).map(|b| b.title).collect::<Vec<_>>();
        assert_eq!(titles("version control"), ["Pro Git"]);
        assert_eq!(titles("python").len(), 3);
        assert!(titles("whales").is_empty());
        assert!(
            all()
                .filter_map(|b| b.cover)
                .all(|c| image::load_from_memory(c).is_ok())
        );
    }

    /// Asks the real site: `cargo test -p livre-app -- --ignored`.
    #[test]
    #[ignore = "needs the internet"]
    fn all_are_still_there() {
        for book in all() {
            for url in book.addresses() {
                let answer = covers::agent().head(&url).call();
                let size = answer.unwrap().header("content-length").unwrap().parse();
                assert!(size.unwrap_or(0u64) > 1_000_000, "{url}");
            }
        }
    }
}
