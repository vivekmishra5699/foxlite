//! `!bangs` in the address bar: `!w rust`, `rust !gh`, `!yt lofi` go straight
//! to that site's own search. Resolved here, from a built-in table — nothing
//! is looked up over the network, and the text never reaches the default
//! search engine first. A bang alone (`!w`) opens the site; an unknown bang,
//! or text that merely contains `!` ("wow!", "5! = 120"), is left alone and
//! searched normally.
//!
//! The table is written for Foxlite from each site's public search URL (no
//! third-party bang database is embedded). Rows are `(trigger, site name,
//! URL template)`; `{q}` is replaced by the percent-encoded query. Aliases are
//! separate rows. Kept sorted by trigger for a binary search — a unit test
//! checks order, uniqueness and every template.

use url::Url;

/// A bang the user typed, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// Site name ("Wikipedia").
    pub name: &'static str,
    /// Where to go.
    pub url: Url,
    /// The search terms (empty: a bare bang → the site's home page).
    pub query: String,
}

impl Resolved {
    /// What the address-bar dropdown says: "Search Wikipedia for rust" /
    /// "Go to Wikipedia".
    pub fn label(&self) -> String {
        if self.query.is_empty() {
            format!("Go to {}", self.name)
        } else {
            format!("Search {} for {}", self.name, self.query)
        }
    }
}

/// One bang for Settings ▸ Search's list.
#[derive(serde::Serialize, Debug)]
pub struct BangInfo {
    pub trigger: &'static str,
    pub name: &'static str,
    /// The site it searches ("en.wikipedia.org").
    pub host: String,
    /// Its search address with an empty query — the list picks the site's
    /// brand mark from it, as the suggestion row does from the full one
    /// (Google Maps is `google.com/maps`, not just Google).
    pub url: String,
}

/// Every bang, sorted by trigger.
pub fn list() -> Vec<BangInfo> {
    BANGS
        .iter()
        .map(|(trigger, name, tpl)| BangInfo {
            trigger,
            name,
            host: home(tpl)
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default(),
            url: tpl.replace("{q}", ""),
        })
        .collect()
}

/// Settings ▸ Search: the built-in bangs.
#[tauri::command]
pub fn list_bangs() -> Vec<BangInfo> {
    list()
}

/// `!trigger` → its table row (trigger matched case-insensitively).
fn lookup(token: &str) -> Option<(&'static str, &'static str)> {
    let t = token.strip_prefix('!')?;
    if t.is_empty() || t.len() > 24 || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let t = t.to_ascii_lowercase();
    BANGS
        .binary_search_by(|(k, _, _)| k.cmp(&t.as_str()))
        .ok()
        .map(|i| (BANGS[i].1, BANGS[i].2))
}

/// Address-bar text with a known bang as its first or last word → where it
/// goes. `None` for anything else (no bang, an unknown bang, a bang in the
/// middle), so the caller treats the text as usual.
pub fn resolve(input: &str) -> Option<Resolved> {
    let words: Vec<&str> = input.split_whitespace().collect();
    let (first, last) = (*words.first()?, *words.last()?);
    let (row, rest) = if let Some(row) = lookup(first) {
        (row, &words[1..])
    } else if let Some(row) = lookup(last) {
        (row, &words[..words.len() - 1])
    } else {
        return None;
    };
    let (name, template) = row;
    let query = rest.join(" ");
    let url = if query.is_empty() {
        home(template)?
    } else {
        Url::parse(&template.replace("{q}", &encode(&query))).ok()?
    };
    Some(Resolved { name, url, query })
}

/// The site's front page: the template's origin.
fn home(template: &str) -> Option<Url> {
    let u = Url::parse(&template.replace("{q}", "")).ok()?;
    Url::parse(&format!("{}://{}/", u.scheme(), u.host_str()?)).ok()
}

/// Percent-encode every byte but RFC 3986's unreserved characters, so the
/// query is safe in a query string, a path segment or a fragment alike
/// (space → `%20`, `+` → `%2B`, `/` → `%2F`).
fn encode(q: &str) -> String {
    let mut out = String::with_capacity(q.len() * 3);
    for b in q.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// (trigger, site name, URL template) — sorted by trigger.
#[rustfmt::skip]
const BANGS: &[(&str, &str, &str)] = &[
    ("a", "Amazon", "https://www.amazon.com/s?k={q}"),
    ("adev", "Apple Developer", "https://developer.apple.com/search/?q={q}"),
    ("adoc", "Android Developers", "https://developer.android.com/s/results?q={q}"),
    ("airbnb", "Airbnb", "https://www.airbnb.com/s/{q}/homes"),
    ("ali", "AliExpress", "https://www.aliexpress.com/wholesale?SearchText={q}"),
    ("aliexpress", "AliExpress", "https://www.aliexpress.com/wholesale?SearchText={q}"),
    ("aljazeera", "Al Jazeera", "https://www.aljazeera.com/search/{q}"),
    ("alt", "AlternativeTo", "https://alternativeto.net/browse/search/?q={q}"),
    ("alternativeto", "AlternativeTo", "https://alternativeto.net/browse/search/?q={q}"),
    ("am", "Apple Music", "https://music.apple.com/us/search?term={q}"),
    ("amaps", "Apple Maps", "https://maps.apple.com/?q={q}"),
    ("amazon", "Amazon", "https://www.amazon.com/s?k={q}"),
    ("android", "Android Developers", "https://developer.android.com/s/results?q={q}"),
    ("anilist", "AniList", "https://anilist.co/search/anime?search={q}"),
    ("ap", "AP News", "https://apnews.com/search?q={q}"),
    ("apkg", "Arch packages", "https://archlinux.org/packages/?q={q}"),
    ("apnews", "AP News", "https://apnews.com/search?q={q}"),
    ("apple", "Apple", "https://www.apple.com/us/search/{q}"),
    ("appledev", "Apple Developer", "https://developer.apple.com/search/?q={q}"),
    ("applemaps", "Apple Maps", "https://maps.apple.com/?q={q}"),
    ("applemusic", "Apple Music", "https://music.apple.com/us/search?term={q}"),
    ("arch", "ArchWiki", "https://wiki.archlinux.org/index.php?search={q}"),
    ("archive", "Internet Archive", "https://archive.org/search?query={q}"),
    ("archpkg", "Arch packages", "https://archlinux.org/packages/?q={q}"),
    ("archwiki", "ArchWiki", "https://wiki.archlinux.org/index.php?search={q}"),
    ("ars", "Ars Technica", "https://arstechnica.com/search/?query={q}"),
    ("arstechnica", "Ars Technica", "https://arstechnica.com/search/?query={q}"),
    ("arxiv", "arXiv", "https://arxiv.org/search/?searchtype=all&query={q}"),
    ("askdifferent", "Ask Different", "https://apple.stackexchange.com/search?q={q}"),
    ("askubuntu", "Ask Ubuntu", "https://askubuntu.com/search?q={q}"),
    ("au", "Ask Ubuntu", "https://askubuntu.com/search?q={q}"),
    ("aur", "AUR", "https://aur.archlinux.org/packages?K={q}"),
    ("aw", "ArchWiki", "https://wiki.archlinux.org/index.php?search={q}"),
    ("aws", "AWS docs", "https://docs.aws.amazon.com/search/doc-search.html?searchQuery={q}"),
    ("azau", "Amazon.com.au", "https://www.amazon.com.au/s?k={q}"),
    ("azca", "Amazon.ca", "https://www.amazon.ca/s?k={q}"),
    ("azde", "Amazon.de", "https://www.amazon.de/s?k={q}"),
    ("azes", "Amazon.es", "https://www.amazon.es/s?k={q}"),
    ("azfr", "Amazon.fr", "https://www.amazon.fr/s?k={q}"),
    ("azin", "Amazon.in", "https://www.amazon.in/s?k={q}"),
    ("azit", "Amazon.it", "https://www.amazon.it/s?k={q}"),
    ("azjp", "Amazon.co.jp", "https://www.amazon.co.jp/s?k={q}"),
    ("azuk", "Amazon UK", "https://www.amazon.co.uk/s?k={q}"),
    ("b", "Bing", "https://www.bing.com/search?q={q}"),
    ("baidu", "Baidu", "https://www.baidu.com/s?wd={q}"),
    ("bandcamp", "Bandcamp", "https://bandcamp.com/search?q={q}"),
    ("bbc", "BBC", "https://www.bbc.co.uk/search?q={q}"),
    ("bby", "Best Buy", "https://www.bestbuy.com/site/searchpage.jsp?st={q}"),
    ("bc", "Bandcamp", "https://bandcamp.com/search?q={q}"),
    ("behance", "Behance", "https://www.behance.net/search/projects?search={q}"),
    ("bestbuy", "Best Buy", "https://www.bestbuy.com/site/searchpage.jsp?st={q}"),
    ("bh", "B&H Photo", "https://www.bhphotovideo.com/c/search?q={q}"),
    ("bi", "Bing Images", "https://www.bing.com/images/search?q={q}"),
    ("bimages", "Bing Images", "https://www.bing.com/images/search?q={q}"),
    ("bing", "Bing", "https://www.bing.com/search?q={q}"),
    ("bloomberg", "Bloomberg", "https://www.bloomberg.com/search?query={q}"),
    ("bluesky", "Bluesky", "https://bsky.app/search?q={q}"),
    ("bm", "Bing Maps", "https://www.bing.com/maps?q={q}"),
    ("bmaps", "Bing Maps", "https://www.bing.com/maps?q={q}"),
    ("bn", "Bing News", "https://www.bing.com/news/search?q={q}"),
    ("bnews", "Bing News", "https://www.bing.com/news/search?q={q}"),
    ("booking", "Booking.com", "https://www.booking.com/searchresults.html?ss={q}"),
    ("brave", "Brave Search", "https://search.brave.com/search?q={q}"),
    ("brew", "Homebrew", "https://formulae.brew.sh/formula/{q}"),
    ("britannica", "Britannica", "https://www.britannica.com/search?query={q}"),
    ("bsky", "Bluesky", "https://bsky.app/search?q={q}"),
    ("bt", "Bing Translator", "https://www.bing.com/translator?from=auto&to=en&text={q}"),
    ("bundlephobia", "Bundlephobia", "https://bundlephobia.com/package/{q}"),
    ("cambridge", "Cambridge Dictionary", "https://dictionary.cambridge.org/dictionary/english/{q}"),
    ("camel", "camelcamelcamel", "https://camelcamelcamel.com/search?sq={q}"),
    ("caniuse", "Can I use", "https://caniuse.com/?search={q}"),
    ("cd", "Cambridge Dictionary", "https://dictionary.cambridge.org/dictionary/english/{q}"),
    ("chatgpt", "ChatGPT", "https://chatgpt.com/?q={q}"),
    ("cheat", "cheat.sh", "https://cheat.sh/{q}"),
    ("ciu", "Can I use", "https://caniuse.com/?search={q}"),
    ("claude", "Claude", "https://claude.ai/new?q={q}"),
    ("cnn", "CNN", "https://edition.cnn.com/search?q={q}"),
    ("cocoapods", "CocoaPods", "https://cocoapods.org/?q={q}"),
    ("codeberg", "Codeberg", "https://codeberg.org/explore/repos?q={q}"),
    ("codepen", "CodePen", "https://codepen.io/search/pens?q={q}"),
    ("collins", "Collins Dictionary", "https://www.collinsdictionary.com/dictionary/english/{q}"),
    ("commons", "Wikimedia Commons", "https://commons.wikimedia.org/w/index.php?search={q}"),
    ("composer", "Packagist", "https://packagist.org/?query={q}"),
    ("cpan", "MetaCPAN", "https://metacpan.org/search?q={q}"),
    ("cpp", "cppreference", "https://en.cppreference.com/mwiki/index.php?search={q}"),
    ("cppref", "cppreference", "https://en.cppreference.com/mwiki/index.php?search={q}"),
    ("crate", "crates.io", "https://crates.io/search?q={q}"),
    ("crates", "crates.io", "https://crates.io/search?q={q}"),
    ("crt", "crt.sh", "https://crt.sh/?q={q}"),
    ("crtsh", "crt.sh", "https://crt.sh/?q={q}"),
    ("cve", "CVE", "https://www.cve.org/CVERecord/SearchResults?query={q}"),
    ("d", "Merriam-Webster", "https://www.merriam-webster.com/dictionary/{q}"),
    ("da", "DeviantArt", "https://www.deviantart.com/search?q={q}"),
    ("dailymotion", "Dailymotion", "https://www.dailymotion.com/search/{q}"),
    ("dart", "pub.dev", "https://pub.dev/packages?q={q}"),
    ("ddg", "DuckDuckGo", "https://duckduckgo.com/?q={q}"),
    ("ddgi", "DuckDuckGo Images", "https://duckduckgo.com/?q={q}&ia=images&iax=images"),
    ("ddgn", "DuckDuckGo News", "https://duckduckgo.com/?q={q}&ia=news&iar=news"),
    ("ddgv", "DuckDuckGo Videos", "https://duckduckgo.com/?q={q}&ia=videos&iax=videos"),
    ("deb", "Debian packages", "https://packages.debian.org/search?keywords={q}"),
    ("debian", "Debian packages", "https://packages.debian.org/search?keywords={q}"),
    ("deepl", "DeepL Translator", "https://www.deepl.com/translator#auto/en/{q}"),
    ("define", "Merriam-Webster", "https://www.merriam-webster.com/dictionary/{q}"),
    ("devdocs", "DevDocs", "https://devdocs.io/#q={q}"),
    ("deviantart", "DeviantArt", "https://www.deviantart.com/search?q={q}"),
    ("devto", "DEV Community", "https://dev.to/search?q={q}"),
    ("dict", "Dictionary.com", "https://www.dictionary.com/browse/{q}"),
    ("dictcc", "dict.cc", "https://www.dict.cc/?s={q}"),
    ("dictionary", "Dictionary.com", "https://www.dictionary.com/browse/{q}"),
    ("discogs", "Discogs", "https://www.discogs.com/search/?q={q}"),
    ("docker", "Docker Hub", "https://hub.docker.com/search?q={q}"),
    ("dockerhub", "Docker Hub", "https://hub.docker.com/search?q={q}"),
    ("docsrs", "Docs.rs", "https://docs.rs/releases/search?query={q}"),
    ("doi", "DOI", "https://doi.org/{q}"),
    ("down", "Down for everyone?", "https://downforeveryoneorjustme.com/{q}"),
    ("dribbble", "Dribbble", "https://dribbble.com/search/{q}"),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q={q}"),
    ("e", "eBay", "https://www.ebay.com/sch/i.html?_nkw={q}"),
    ("eb", "Britannica", "https://www.britannica.com/search?query={q}"),
    ("ebay", "eBay", "https://www.ebay.com/sch/i.html?_nkw={q}"),
    ("ebayde", "eBay.de", "https://www.ebay.de/sch/i.html?_nkw={q}"),
    ("ebayuk", "eBay UK", "https://www.ebay.co.uk/sch/i.html?_nkw={q}"),
    ("ecosia", "Ecosia", "https://www.ecosia.org/search?q={q}"),
    ("edgar", "SEC EDGAR", "https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&company={q}"),
    ("emoji", "Emojipedia", "https://emojipedia.org/search?q={q}"),
    ("emojipedia", "Emojipedia", "https://emojipedia.org/search?q={q}"),
    ("etsy", "Etsy", "https://www.etsy.com/search?q={q}"),
    ("etym", "Etymonline", "https://www.etymonline.com/search?q={q}"),
    ("etymonline", "Etymonline", "https://www.etymonline.com/search?q={q}"),
    ("explain", "explainshell", "https://explainshell.com/explain?cmd={q}"),
    ("explainshell", "explainshell", "https://explainshell.com/explain?cmd={q}"),
    ("facebook", "Facebook", "https://www.facebook.com/search/top/?q={q}"),
    ("fandom", "Fandom", "https://community.fandom.com/wiki/Special:Search?query={q}"),
    ("fb", "Facebook", "https://www.facebook.com/search/top/?q={q}"),
    ("fdroid", "F-Droid", "https://search.f-droid.org/?q={q}"),
    ("flathub", "Flathub", "https://flathub.org/apps/search?q={q}"),
    ("flickr", "Flickr", "https://www.flickr.com/search/?text={q}"),
    ("flights", "Google Flights", "https://www.google.com/travel/flights?q={q}"),
    ("flipkart", "Flipkart", "https://www.flipkart.com/search?q={q}"),
    ("fonts", "Google Fonts", "https://fonts.google.com/?query={q}"),
    ("forvo", "Forvo", "https://forvo.com/search/{q}/"),
    ("g", "Google", "https://www.google.com/search?q={q}"),
    ("gb", "Google Books", "https://www.google.com/search?tbm=bks&q={q}"),
    ("gbooks", "Google Books", "https://www.google.com/search?tbm=bks&q={q}"),
    ("gem", "RubyGems", "https://rubygems.org/search?query={q}"),
    ("genius", "Genius", "https://genius.com/search?q={q}"),
    ("gentoo", "Gentoo Wiki", "https://wiki.gentoo.org/index.php?search={q}"),
    ("gf", "Google Flights", "https://www.google.com/travel/flights?q={q}"),
    ("gfin", "Google Finance", "https://www.google.com/finance?q={q}"),
    ("gfonts", "Google Fonts", "https://fonts.google.com/?query={q}"),
    ("gh", "GitHub", "https://github.com/search?q={q}"),
    ("ghc", "GitHub code", "https://github.com/search?type=code&q={q}"),
    ("ghcode", "GitHub code", "https://github.com/search?type=code&q={q}"),
    ("ghi", "GitHub issues", "https://github.com/search?type=issues&q={q}"),
    ("ghissues", "GitHub issues", "https://github.com/search?type=issues&q={q}"),
    ("ghu", "GitHub users", "https://github.com/search?type=users&q={q}"),
    ("ghuser", "GitHub users", "https://github.com/search?type=users&q={q}"),
    ("gi", "Google Images", "https://www.google.com/search?tbm=isch&q={q}"),
    ("gif", "GIPHY", "https://giphy.com/search/{q}"),
    ("gimages", "Google Images", "https://www.google.com/search?tbm=isch&q={q}"),
    ("giphy", "GIPHY", "https://giphy.com/search/{q}"),
    ("gist", "GitHub Gist", "https://gist.github.com/search?q={q}"),
    ("github", "GitHub", "https://github.com/search?q={q}"),
    ("gitlab", "GitLab", "https://gitlab.com/search?search={q}"),
    ("gl", "GitLab", "https://gitlab.com/search?search={q}"),
    ("glassdoor", "Glassdoor", "https://www.glassdoor.com/Search/results.htm?keyword={q}"),
    ("gm", "Google Maps", "https://www.google.com/maps/search/{q}"),
    ("gmaps", "Google Maps", "https://www.google.com/maps/search/{q}"),
    ("gn", "Google News", "https://news.google.com/search?q={q}"),
    ("gnews", "Google News", "https://news.google.com/search?q={q}"),
    ("go", "Go packages", "https://pkg.go.dev/search?q={q}"),
    ("godoc", "Go packages", "https://pkg.go.dev/search?q={q}"),
    ("gog", "GOG", "https://www.gog.com/en/games?query={q}"),
    ("goodreads", "Goodreads", "https://www.goodreads.com/search?q={q}"),
    ("google", "Google", "https://www.google.com/search?q={q}"),
    ("gopkg", "Go packages", "https://pkg.go.dev/search?q={q}"),
    ("gpt", "ChatGPT", "https://chatgpt.com/?q={q}"),
    ("gr", "Goodreads", "https://www.goodreads.com/search?q={q}"),
    ("gradle", "Gradle plugins", "https://plugins.gradle.org/search?term={q}"),
    ("gs", "Google Scholar", "https://scholar.google.com/scholar?q={q}"),
    ("gshop", "Google Shopping", "https://www.google.com/search?tbm=shop&q={q}"),
    ("gt", "Google Translate", "https://translate.google.com/?sl=auto&tl=en&op=translate&text={q}"),
    ("gutenberg", "Project Gutenberg", "https://www.gutenberg.org/ebooks/search/?query={q}"),
    ("gv", "Google Videos", "https://www.google.com/search?tbm=vid&q={q}"),
    ("gvideos", "Google Videos", "https://www.google.com/search?tbm=vid&q={q}"),
    ("hackage", "Hackage", "https://hackage.haskell.org/packages/search?terms={q}"),
    ("hackernews", "Hacker News", "https://hn.algolia.com/?q={q}"),
    ("hex", "Hex (Elixir)", "https://hex.pm/packages?search={q}"),
    ("hexdocs", "HexDocs", "https://hexdocs.pm/elixir/search.html?q={q}"),
    ("hf", "Hugging Face", "https://huggingface.co/models?search={q}"),
    ("hn", "Hacker News", "https://hn.algolia.com/?q={q}"),
    ("homebrew", "Homebrew", "https://formulae.brew.sh/formula/{q}"),
    ("hoogle", "Hoogle", "https://hoogle.haskell.org/?hoogle={q}"),
    ("huggingface", "Hugging Face", "https://huggingface.co/models?search={q}"),
    ("i", "DuckDuckGo Images", "https://duckduckgo.com/?q={q}&ia=images&iax=images"),
    ("ia", "Internet Archive", "https://archive.org/search?query={q}"),
    ("iconify", "Iconify", "https://icon-sets.iconify.design/?query={q}"),
    ("icons", "Iconify", "https://icon-sets.iconify.design/?query={q}"),
    ("idealo", "idealo", "https://www.idealo.de/preisvergleich/MainSearchProductCategory.html?q={q}"),
    ("ikea", "IKEA", "https://www.ikea.com/us/en/search/?q={q}"),
    ("imdb", "IMDb", "https://www.imdb.com/find/?q={q}"),
    ("indeed", "Indeed", "https://www.indeed.com/jobs?q={q}"),
    ("investopedia", "Investopedia", "https://www.investopedia.com/search?q={q}"),
    ("isup", "Down for everyone?", "https://downforeveryoneorjustme.com/{q}"),
    ("itch", "itch.io", "https://itch.io/search?q={q}"),
    ("jisho", "Jisho", "https://jisho.org/search/{q}"),
    ("jsr", "JSR", "https://jsr.io/packages?search={q}"),
    ("justwatch", "JustWatch", "https://www.justwatch.com/us/search?q={q}"),
    ("jw", "JustWatch", "https://www.justwatch.com/us/search?q={q}"),
    ("k8s", "Kubernetes docs", "https://kubernetes.io/search/?q={q}"),
    ("kaggle", "Kaggle", "https://www.kaggle.com/search?q={q}"),
    ("kagi", "Kagi", "https://kagi.com/search?q={q}"),
    ("kubernetes", "Kubernetes docs", "https://kubernetes.io/search/?q={q}"),
    ("lastfm", "Last.fm", "https://www.last.fm/search?q={q}"),
    ("lb", "Letterboxd", "https://letterboxd.com/search/{q}/"),
    ("leo", "LEO", "https://dict.leo.org/englisch-deutsch/{q}"),
    ("letterboxd", "Letterboxd", "https://letterboxd.com/search/{q}/"),
    ("li", "LinkedIn", "https://www.linkedin.com/search/results/all/?keywords={q}"),
    ("librs", "lib.rs", "https://lib.rs/search?q={q}"),
    ("linguee", "Linguee", "https://www.linguee.com/english-german/search?query={q}"),
    ("linkedin", "LinkedIn", "https://www.linkedin.com/search/results/all/?keywords={q}"),
    ("lobsters", "Lobsters", "https://lobste.rs/search?what=stories&q={q}"),
    ("lyrics", "Genius", "https://genius.com/search?q={q}"),
    ("m", "Google Maps", "https://www.google.com/maps/search/{q}"),
    ("mal", "MyAnimeList", "https://myanimelist.net/search/all?q={q}"),
    ("man", "man pages", "https://man.archlinux.org/search?q={q}"),
    ("maps", "Google Maps", "https://www.google.com/maps/search/{q}"),
    ("math", "Mathematics SE", "https://math.stackexchange.com/search?q={q}"),
    ("maven", "Maven Central", "https://central.sonatype.com/search?q={q}"),
    ("mb", "MusicBrainz", "https://musicbrainz.org/search?type=artist&query={q}"),
    ("mc", "Metacritic", "https://www.metacritic.com/search/{q}/"),
    ("mdbg", "MDBG Chinese", "https://www.mdbg.net/chinese/dictionary?page=worddict&wdqb={q}"),
    ("mdn", "MDN Web Docs", "https://developer.mozilla.org/en-US/search?q={q}"),
    ("medium", "Medium", "https://medium.com/search?q={q}"),
    ("merriam", "Merriam-Webster", "https://www.merriam-webster.com/dictionary/{q}"),
    ("metacpan", "MetaCPAN", "https://metacpan.org/search?q={q}"),
    ("metacritic", "Metacritic", "https://www.metacritic.com/search/{q}/"),
    ("mojeek", "Mojeek", "https://www.mojeek.com/search?q={q}"),
    ("msdn", "Microsoft Learn", "https://learn.microsoft.com/en-us/search/?terms={q}"),
    ("mslearn", "Microsoft Learn", "https://learn.microsoft.com/en-us/search/?terms={q}"),
    ("musicbrainz", "MusicBrainz", "https://musicbrainz.org/search?type=artist&query={q}"),
    ("mvn", "Maven Central", "https://central.sonatype.com/search?q={q}"),
    ("mw", "Merriam-Webster", "https://www.merriam-webster.com/dictionary/{q}"),
    ("myanimelist", "MyAnimeList", "https://myanimelist.net/search/all?q={q}"),
    ("n", "DuckDuckGo News", "https://duckduckgo.com/?q={q}&ia=news&iar=news"),
    ("naver", "Naver", "https://search.naver.com/search.naver?query={q}"),
    ("netflix", "Netflix", "https://www.netflix.com/search?q={q}"),
    ("newegg", "Newegg", "https://www.newegg.com/p/pl?d={q}"),
    ("nf", "Netflix", "https://www.netflix.com/search?q={q}"),
    ("nix", "Nix packages", "https://search.nixos.org/packages?query={q}"),
    ("nixopts", "NixOS options", "https://search.nixos.org/options?query={q}"),
    ("nixpkgs", "Nix packages", "https://search.nixos.org/packages?query={q}"),
    ("npm", "npm", "https://www.npmjs.com/search?q={q}"),
    ("npr", "NPR", "https://www.npr.org/search/?query={q}"),
    ("nuget", "NuGet", "https://www.nuget.org/packages?q={q}"),
    ("nyt", "The New York Times", "https://www.nytimes.com/search?query={q}"),
    ("oeis", "OEIS", "https://oeis.org/search?q={q}"),
    ("ol", "Open Library", "https://openlibrary.org/search?q={q}"),
    ("openlibrary", "Open Library", "https://openlibrary.org/search?q={q}"),
    ("openstreetmap", "OpenStreetMap", "https://www.openstreetmap.org/search?query={q}"),
    ("osm", "OpenStreetMap", "https://www.openstreetmap.org/search?query={q}"),
    ("packagist", "Packagist", "https://packagist.org/?query={q}"),
    ("pcgw", "PCGamingWiki", "https://www.pcgamingwiki.com/w/index.php?search={q}"),
    ("perplexity", "Perplexity", "https://www.perplexity.ai/search?q={q}"),
    ("pexels", "Pexels", "https://www.pexels.com/search/{q}/"),
    ("pg", "Project Gutenberg", "https://www.gutenberg.org/ebooks/search/?query={q}"),
    ("ph", "Product Hunt", "https://www.producthunt.com/search?q={q}"),
    ("php", "PHP manual", "https://www.php.net/search.php?pattern={q}"),
    ("pin", "Pinterest", "https://www.pinterest.com/search/pins/?q={q}"),
    ("pinterest", "Pinterest", "https://www.pinterest.com/search/pins/?q={q}"),
    ("pip", "PyPI", "https://pypi.org/search/?q={q}"),
    ("pod", "CocoaPods", "https://cocoapods.org/?q={q}"),
    ("ppl", "Perplexity", "https://www.perplexity.ai/search?q={q}"),
    ("producthunt", "Product Hunt", "https://www.producthunt.com/search?q={q}"),
    ("protondb", "ProtonDB", "https://www.protondb.com/search?q={q}"),
    ("pub", "pub.dev", "https://pub.dev/packages?q={q}"),
    ("pubmed", "PubMed", "https://pubmed.ncbi.nlm.nih.gov/?term={q}"),
    ("py", "Python docs", "https://docs.python.org/3/search.html?q={q}"),
    ("pypi", "PyPI", "https://pypi.org/search/?q={q}"),
    ("python", "Python docs", "https://docs.python.org/3/search.html?q={q}"),
    ("quora", "Quora", "https://www.quora.com/search?q={q}"),
    ("qwant", "Qwant", "https://www.qwant.com/?q={q}"),
    ("r", "Reddit", "https://www.reddit.com/search/?q={q}"),
    ("reddit", "Reddit", "https://www.reddit.com/search/?q={q}"),
    ("reuters", "Reuters", "https://www.reuters.com/site-search/?query={q}"),
    ("reverso", "Reverso Context", "https://context.reverso.net/translation/english-french/{q}"),
    ("rfc", "IETF RFCs", "https://datatracker.ietf.org/doc/search?rfcs=on&name={q}"),
    ("rhyme", "RhymeZone", "https://www.rhymezone.com/r/rhyme.cgi?typeofrhyme=perfect&Word={q}"),
    ("rhymezone", "RhymeZone", "https://www.rhymezone.com/r/rhyme.cgi?typeofrhyme=perfect&Word={q}"),
    ("rottentomatoes", "Rotten Tomatoes", "https://www.rottentomatoes.com/search?search={q}"),
    ("rs", "Rust std docs", "https://doc.rust-lang.org/std/?search={q}"),
    ("rt", "Rotten Tomatoes", "https://www.rottentomatoes.com/search?search={q}"),
    ("rubydoc", "Ruby docs", "https://ruby-doc.org/search.html?q={q}"),
    ("rubygems", "RubyGems", "https://rubygems.org/search?query={q}"),
    ("rust", "Rust std docs", "https://doc.rust-lang.org/std/?search={q}"),
    ("sc", "SoundCloud", "https://soundcloud.com/search?q={q}"),
    ("scholar", "Google Scholar", "https://scholar.google.com/scholar?q={q}"),
    ("se", "Stack Exchange", "https://stackexchange.com/search?q={q}"),
    ("sec", "SEC EDGAR", "https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&company={q}"),
    ("semanticscholar", "Semantic Scholar", "https://www.semanticscholar.org/search?q={q}"),
    ("serverfault", "Server Fault", "https://serverfault.com/search?q={q}"),
    ("sf", "Server Fault", "https://serverfault.com/search?q={q}"),
    ("sg", "Sourcegraph", "https://sourcegraph.com/search?q={q}"),
    ("shodan", "Shodan", "https://www.shodan.io/search?query={q}"),
    ("shopping", "Google Shopping", "https://www.google.com/search?tbm=shop&q={q}"),
    ("snap", "Snapcraft", "https://snapcraft.io/search?q={q}"),
    ("so", "Stack Overflow", "https://stackoverflow.com/search?q={q}"),
    ("soundcloud", "SoundCloud", "https://soundcloud.com/search?q={q}"),
    ("sourcegraph", "Sourcegraph", "https://sourcegraph.com/search?q={q}"),
    ("sourcehut", "sourcehut", "https://sr.ht/projects?search={q}"),
    ("sp", "Startpage", "https://www.startpage.com/sp/search?query={q}"),
    ("spi", "Swift Package Index", "https://swiftpackageindex.com/search?query={q}"),
    ("spotify", "Spotify", "https://open.spotify.com/search/{q}"),
    ("srht", "sourcehut", "https://sr.ht/projects?search={q}"),
    ("ss", "Semantic Scholar", "https://www.semanticscholar.org/search?q={q}"),
    ("ssllabs", "SSL Labs", "https://www.ssllabs.com/ssltest/analyze.html?d={q}"),
    ("stackexchange", "Stack Exchange", "https://stackexchange.com/search?q={q}"),
    ("stackoverflow", "Stack Overflow", "https://stackoverflow.com/search?q={q}"),
    ("startpage", "Startpage", "https://www.startpage.com/sp/search?query={q}"),
    ("steam", "Steam", "https://store.steampowered.com/search/?term={q}"),
    ("su", "Super User", "https://superuser.com/search?q={q}"),
    ("substack", "Substack", "https://substack.com/search/{q}"),
    ("superuser", "Super User", "https://superuser.com/search?q={q}"),
    ("swift", "Swift Package Index", "https://swiftpackageindex.com/search?query={q}"),
    ("syn", "Thesaurus.com", "https://www.thesaurus.com/browse/{q}"),
    ("ta", "Tripadvisor", "https://www.tripadvisor.com/Search?q={q}"),
    ("target", "Target", "https://www.target.com/s?searchTerm={q}"),
    ("terraform", "Terraform Registry", "https://registry.terraform.io/search/providers?q={q}"),
    ("tf", "Terraform Registry", "https://registry.terraform.io/search/providers?q={q}"),
    ("thesaurus", "Thesaurus.com", "https://www.thesaurus.com/browse/{q}"),
    ("threads", "Threads", "https://www.threads.net/search?q={q}"),
    ("tiktok", "TikTok", "https://www.tiktok.com/search?q={q}"),
    ("tmdb", "TMDB", "https://www.themoviedb.org/search?query={q}"),
    ("translate", "Google Translate", "https://translate.google.com/?sl=auto&tl=en&op=translate&text={q}"),
    ("tripadvisor", "Tripadvisor", "https://www.tripadvisor.com/Search?q={q}"),
    ("tumblr", "Tumblr", "https://www.tumblr.com/search/{q}"),
    ("tw", "X (Twitter)", "https://x.com/search?q={q}"),
    ("twitch", "Twitch", "https://www.twitch.tv/search?term={q}"),
    ("twitter", "X (Twitter)", "https://x.com/search?q={q}"),
    ("ubuntu", "Ubuntu packages", "https://packages.ubuntu.com/search?keywords={q}"),
    ("ud", "Urban Dictionary", "https://www.urbandictionary.com/define.php?term={q}"),
    ("unsplash", "Unsplash", "https://unsplash.com/s/photos/{q}"),
    ("urban", "Urban Dictionary", "https://www.urbandictionary.com/define.php?term={q}"),
    ("ux", "Unix & Linux SE", "https://unix.stackexchange.com/search?q={q}"),
    ("v", "DuckDuckGo Videos", "https://duckduckgo.com/?q={q}&ia=videos&iax=videos"),
    ("vimeo", "Vimeo", "https://vimeo.com/search?q={q}"),
    ("vsc", "VS Code Marketplace", "https://marketplace.visualstudio.com/search?target=VSCode&term={q}"),
    ("vscode", "VS Code Marketplace", "https://marketplace.visualstudio.com/search?target=VSCode&term={q}"),
    ("w", "Wikipedia", "https://en.wikipedia.org/w/index.php?search={q}"),
    ("wa", "Wolfram|Alpha", "https://www.wolframalpha.com/input?i={q}"),
    ("walmart", "Walmart", "https://www.walmart.com/search?q={q}"),
    ("wayback", "Wayback Machine", "https://web.archive.org/web/*/{q}"),
    ("wb", "Wayback Machine", "https://web.archive.org/web/*/{q}"),
    ("wc", "Wikimedia Commons", "https://commons.wikimedia.org/w/index.php?search={q}"),
    ("wd", "Wikidata", "https://www.wikidata.org/w/index.php?search={q}"),
    ("wde", "Wikipedia (Deutsch)", "https://de.wikipedia.org/w/index.php?search={q}"),
    ("weather", "Weather (Google)", "https://www.google.com/search?q=weather+{q}"),
    ("wes", "Wikipedia (español)", "https://es.wikipedia.org/w/index.php?search={q}"),
    ("wfr", "Wikipedia (français)", "https://fr.wikipedia.org/w/index.php?search={q}"),
    ("whi", "Wikipedia (हिन्दी)", "https://hi.wikipedia.org/w/index.php?search={q}"),
    ("whois", "Whois", "https://who.is/whois/{q}"),
    ("wiki", "Wikipedia", "https://en.wikipedia.org/w/index.php?search={q}"),
    ("wikibooks", "Wikibooks", "https://en.wikibooks.org/w/index.php?search={q}"),
    ("wikidata", "Wikidata", "https://www.wikidata.org/w/index.php?search={q}"),
    ("wikinews", "Wikinews", "https://en.wikinews.org/w/index.php?search={q}"),
    ("wikipedia", "Wikipedia", "https://en.wikipedia.org/w/index.php?search={q}"),
    ("wikiquote", "Wikiquote", "https://en.wikiquote.org/w/index.php?search={q}"),
    ("wikivoyage", "Wikivoyage", "https://en.wikivoyage.org/w/index.php?search={q}"),
    ("wikt", "Wiktionary", "https://en.wiktionary.org/w/index.php?search={q}"),
    ("wiktionary", "Wiktionary", "https://en.wiktionary.org/w/index.php?search={q}"),
    ("wired", "Wired", "https://www.wired.com/search/?q={q}"),
    ("wit", "Wikipedia (italiano)", "https://it.wikipedia.org/w/index.php?search={q}"),
    ("wja", "Wikipedia (日本語)", "https://ja.wikipedia.org/w/index.php?search={q}"),
    ("wnl", "Wikipedia (Nederlands)", "https://nl.wikipedia.org/w/index.php?search={q}"),
    ("wolfram", "Wolfram|Alpha", "https://www.wolframalpha.com/input?i={q}"),
    ("wolframalpha", "Wolfram|Alpha", "https://www.wolframalpha.com/input?i={q}"),
    ("wordreference", "WordReference", "https://www.wordreference.com/definition/{q}"),
    ("wpl", "Wikipedia (polski)", "https://pl.wikipedia.org/w/index.php?search={q}"),
    ("wpt", "Wikipedia (português)", "https://pt.wikipedia.org/w/index.php?search={q}"),
    ("wq", "Wikiquote", "https://en.wikiquote.org/w/index.php?search={q}"),
    ("wr", "WordReference", "https://www.wordreference.com/definition/{q}"),
    ("wru", "Wikipedia (русский)", "https://ru.wikipedia.org/w/index.php?search={q}"),
    ("wsj", "The Wall Street Journal", "https://www.wsj.com/search?query={q}"),
    ("wsv", "Wikipedia (svenska)", "https://sv.wikipedia.org/w/index.php?search={q}"),
    ("wtr", "Wikipedia (Türkçe)", "https://tr.wikipedia.org/w/index.php?search={q}"),
    ("wuk", "Wikipedia (українська)", "https://uk.wikipedia.org/w/index.php?search={q}"),
    ("wv", "Wikivoyage", "https://en.wikivoyage.org/w/index.php?search={q}"),
    ("wzh", "Wikipedia (中文)", "https://zh.wikipedia.org/w/index.php?search={q}"),
    ("x", "X (Twitter)", "https://x.com/search?q={q}"),
    ("yahoo", "Yahoo", "https://search.yahoo.com/search?p={q}"),
    ("yahoofinance", "Yahoo Finance", "https://finance.yahoo.com/quote/{q}"),
    ("yandex", "Yandex", "https://yandex.com/search/?text={q}"),
    ("yelp", "Yelp", "https://www.yelp.com/search?find_desc={q}"),
    ("yf", "Yahoo Finance", "https://finance.yahoo.com/quote/{q}"),
    ("you", "You.com", "https://you.com/search?q={q}"),
    ("youtube", "YouTube", "https://www.youtube.com/results?search_query={q}"),
    ("yt", "YouTube", "https://www.youtube.com/results?search_query={q}"),
    ("ytm", "YouTube Music", "https://music.youtube.com/search?q={q}"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn go(s: &str) -> Option<String> {
        resolve(s).map(|r| r.url.to_string())
    }

    #[test]
    fn table_is_sorted_unique_and_valid() {
        for pair in BANGS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "unsorted / duplicate: {:?}", pair);
        }
        for (t, name, tpl) in BANGS {
            assert!(!name.is_empty());
            assert!(
                t.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "{t}"
            );
            assert!(tpl.starts_with("https://"), "{t}");
            assert_eq!(tpl.matches("{q}").count(), 1, "{t}");
            assert!(Url::parse(&tpl.replace("{q}", "x")).is_ok(), "{t}");
            assert!(home(tpl).is_some(), "{t}");
        }
        assert!(BANGS.len() > 300);
    }

    #[test]
    fn bang_at_start_or_end() {
        assert_eq!(
            go("!w rust").as_deref(),
            Some("https://en.wikipedia.org/w/index.php?search=rust")
        );
        assert_eq!(
            go("rust !gh").as_deref(),
            Some("https://github.com/search?q=rust")
        );
        assert_eq!(
            go("!yt lofi hip hop").as_deref(),
            Some("https://www.youtube.com/results?search_query=lofi%20hip%20hop")
        );
        // Extra whitespace is not part of the query.
        assert_eq!(
            go("   lofi   hip  !yt  ").as_deref(),
            Some("https://www.youtube.com/results?search_query=lofi%20hip")
        );
        // Both ends: the first bang wins, the other stays in the query.
        let r = resolve("!w rust !gh").unwrap();
        assert_eq!(r.name, "Wikipedia");
        assert_eq!(r.query, "rust !gh");
    }

    #[test]
    fn trigger_is_case_insensitive_query_keeps_case() {
        let r = resolve("!W Rust Lang").unwrap();
        assert_eq!(r.name, "Wikipedia");
        assert_eq!(r.query, "Rust Lang");
        assert!(r.url.as_str().ends_with("search=Rust%20Lang"));
        assert_eq!(r.label(), "Search Wikipedia for Rust Lang");
        assert!(resolve("tokio !GH").is_some());
    }

    #[test]
    fn unknown_bangs_and_stray_exclamation_marks_fall_through() {
        for s in [
            "!zzzzqx rust",
            "rust !nosuchbang",
            "hello!",
            "wow! great",
            "!!",
            "! rust",
            "rust !",
            "5! = 120",
            "!w!",
            "rust !w lang", // a bang in the middle is not one
            "https://example.com/!w",
            "",
            "   ",
        ] {
            assert_eq!(resolve(s), None, "{s:?}");
        }
    }

    #[test]
    fn query_is_percent_encoded() {
        assert_eq!(
            go("!so c++ a&b=c #1 100%").as_deref(),
            Some("https://stackoverflow.com/search?q=c%2B%2B%20a%26b%3Dc%20%231%20100%25")
        );
        assert_eq!(
            go("!w Straße über").as_deref(),
            Some("https://en.wikipedia.org/w/index.php?search=Stra%C3%9Fe%20%C3%BCber")
        );
        // Path and fragment templates get the same safe encoding.
        assert_eq!(
            go("!doi 10.1000/xyz").as_deref(),
            Some("https://doi.org/10.1000%2Fxyz")
        );
        assert_eq!(
            go("!deepl guten tag").as_deref(),
            Some("https://www.deepl.com/translator#auto/en/guten%20tag")
        );
    }

    #[test]
    fn bare_bang_goes_to_the_site() {
        let r = resolve("!w").unwrap();
        assert_eq!(r.url.as_str(), "https://en.wikipedia.org/");
        assert_eq!(r.query, "");
        assert_eq!(r.label(), "Go to Wikipedia");
        assert_eq!(go("  !GH  ").as_deref(), Some("https://github.com/"));
        assert_eq!(
            go("!mdn").as_deref(),
            Some("https://developer.mozilla.org/")
        );
    }

    #[test]
    fn list_has_hosts() {
        let l = list();
        assert_eq!(l.len(), BANGS.len());
        assert!(l
            .iter()
            .any(|b| b.trigger == "w" && b.name == "Wikipedia" && b.host == "en.wikipedia.org"));
        // The list's brand mark is matched on the search address.
        assert!(l
            .iter()
            .any(|b| b.trigger == "m" && b.url == "https://www.google.com/maps/search/"));
        assert!(l.iter().all(|b| !b.url.contains("{q}")));
    }
}
