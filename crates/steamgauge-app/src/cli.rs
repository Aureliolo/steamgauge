use std::{
    io::{IsTerminal as _, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Result;
use clap::{FromArgMatches as _, Parser, Subcommand, ValueEnum};
use steamgauge_core::{
    CrawlOptions, CrawlReport, DEFAULT_BATCH_SIZE, DEFAULT_SHARD_TARGET, SteamClient, StopReason,
    crawl,
    figure_text::{percent, thousands},
};

#[derive(Debug, Clone, Copy, ValueEnum, Default)]
enum Precision {
    /// Indistinguishable from fp32 and the fastest where a GPU exists. Half the download.
    #[default]
    Fp16,
    /// The graph as exported, and the faster of the two on CPU.
    Fp32,
}

impl From<Precision> for steamgauge_core::model::Precision {
    fn from(value: Precision) -> Self {
        match value {
            Precision::Fp16 => Self::Float16,
            Precision::Fp32 => Self::Float32,
        }
    }
}

/// Which encoder turns a review into a vector. Vectors from two encoders are not
/// comparable, so changing this means re-embedding the corpus.
#[derive(Debug, Clone, Copy, ValueEnum, Default)]
enum Model {
    /// multilingual-e5-small. 384 dimensions, MIT, the smallest and fastest of the four.
    E5Small,
    /// multilingual-e5-base. 768 dimensions, MIT.
    E5Base,
    /// snowflake-arctic-embed-m-v2.0. 768 dimensions, Apache-2.0.
    ArcticM2,
    /// gte-multilingual-base. 768 dimensions, Apache-2.0. The most accurate of the four,
    /// measured leave-one-game-out against the reference sets.
    #[default]
    GteBase,
}

impl From<Model> for steamgauge_core::Encoder {
    fn from(value: Model) -> Self {
        match value {
            Model::E5Small => Self::E5Small,
            Model::E5Base => Self::E5Base,
            Model::ArcticM2 => Self::ArcticMediumV2,
            Model::GteBase => Self::GteBase,
        }
    }
}

/// What a pass works on. Named separately from the library's own type because clap owns the
/// spelling a person types and the library owns the one the code reads.
#[derive(Debug, Clone, Copy, ValueEnum, Default)]
enum Grain {
    /// One point a review makes.
    #[default]
    Claim,
    /// A whole review, averaged over everything it says.
    Review,
}

impl From<Grain> for steamgauge_core::taxonomy::Unit {
    fn from(value: Grain) -> Self {
        match value {
            Grain::Claim => Self::Claim,
            Grain::Review => Self::Review,
        }
    }
}

/// How closely the reading pass reads.
#[derive(Debug, Clone, Copy, ValueEnum, Default)]
enum Reading {
    /// Each review becomes the claims it makes.
    #[default]
    Deep,
    /// Each review is one claim.
    Shallow,
}

impl From<Reading> for steamgauge_core::read::Depth {
    fn from(value: Reading) -> Self {
        match value {
            Reading::Deep => Self::Deep,
            Reading::Shallow => Self::Shallow,
        }
    }
}

/// Which games' disagreements go in front of an adjudicator.
#[derive(Debug, Clone, Copy, ValueEnum, Default)]
enum SplitsFrom {
    /// None: the blind sample only.
    None,
    /// The games the reader never saw, which is also where the blind sample comes from.
    HeldOut,
    /// Every labelled game. Seven times the evidence about the sheet, and none about the
    /// model either way, which is why it is the default.
    #[default]
    Everywhere,
}

impl From<SplitsFrom> for steamgauge_core::gold::Splits {
    fn from(value: SplitsFrom) -> Self {
        match value {
            SplitsFrom::None => Self::None,
            SplitsFrom::HeldOut => Self::HeldOut,
            SplitsFrom::Everywhere => Self::Everywhere,
        }
    }
}

const PROGRESS_EVERY_SHARDS: usize = 5;
const PROGRESS_EVERY_TEXTS: u64 = 5_000;

#[derive(Parser, Debug)]
#[command(
    name = "steamgauge",
    version,
    about = "Download a game's Steam reviews and count what players praise and criticise, on \
             this computer.",
    after_help = "Three commands get you a page: `crawl <app id>`, `read <app id>`, \
                  `report <app id>`. The commands under \"Measuring and training the reader\" \
                  are not needed for a report.\n\n\
                  Reviews come from Steam and models from Hugging Face. Nothing you download is \
                  sent anywhere."
)]
struct Cli {
    // No command opens the window, which `lib::run` does before parsing.
    #[command(subcommand)]
    command: Option<Command>,
}

/// The heading `--help` lists the commands in `MEASURING` under.
pub const MEASURING_HEADING: &str = "Measuring and training the reader";

/// The commands that measure and train the reader, none of them needed for a report, which
/// `--help` lists apart from the rest.
pub const MEASURING: &[&str] = &[
    "embed",
    "store-facts",
    "sample-claims",
    "declined",
    "rare-claims",
    "distinct",
    "ingest-induced",
    "ingest-claims",
    "second-opinion",
    "compare-labels",
    "revisit",
    "ingest-revisit",
    "measure-claims",
    "ceiling",
    "gold",
    "ingest-gold",
    "export-training",
    "export-review-facts",
    "export-pool",
    "brief",
];

#[derive(Subcommand, Debug)]
enum Command {
    /// Download every review Steam serves for a game into `data`, with the titles and dates of
    /// its developer's posts.
    Crawl {
        /// Steam app ID, as it appears in the store URL.
        app_id: u32,
        /// Directory to write downloads and crawl state into.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Milliseconds between requests.
        #[arg(long, default_value_t = 250)]
        pace_ms: u64,
        /// Date ranges to download at once. Requests keep the same pace.
        #[arg(long, default_value_t = 4)]
        concurrency: usize,
        /// Reviews in one date range before it is split further.
        #[arg(long, default_value_t = DEFAULT_SHARD_TARGET)]
        shard_target: u64,
        /// Plan a fresh crawl instead of continuing an unfinished one.
        #[arg(long)]
        restart: bool,
    },

    /// Fetch every review written or edited since a game was downloaded or last updated.
    ///
    /// An edited review counts in its newer form. Run `read` afterwards so the figures include
    /// the new reviews. The developer's posts are fetched again too.
    Sweep {
        /// Steam app ID, as it appears in the store URL.
        app_id: u32,
        /// Directory holding the downloads.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Milliseconds between requests.
        #[arg(long, default_value_t = 250)]
        pace_ms: u64,
    },

    /// Embed a game's reviews, for `distinct`.
    Embed {
        /// Steam app ID whose newest download should be embedded.
        app_id: u32,
        /// Directory holding the download.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Reviews per forward pass.
        #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
        batch_size: usize,
        /// Which encoder to embed with. A corpus records this, and vectors from two
        /// encoders are never compared.
        #[arg(long, default_value = "gte-base")]
        model: Model,
        /// Which build of the graph to run. fp16 matches the full graph and is fastest on a
        /// GPU. fp32 is the faster of the two on CPU.
        #[arg(long, default_value = "fp16")]
        precision: Precision,
        /// Where to cache the model. Defaults to the platform cache directory.
        #[arg(long)]
        model_dir: Option<PathBuf>,
        /// What to embed: whole reviews, or the claims they make.
        #[arg(long, default_value = "claim")]
        unit: Grain,
    },

    /// Draw reviews at random, split them into claims, and write batches to be labelled.
    ///
    /// Every claim of every drawn review is labelled, never a subset of them: a review
    /// labelled in part cannot say what share of a corpus names no aspect at all, which is
    /// the first thing worth knowing about one.
    SampleClaims {
        /// Steam app IDs to draw from. Each gets its own set.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the download.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Reviews to draw.
        #[arg(long, default_value_t = 700)]
        reviews: usize,
        /// Reviews per batch file. Around forty is roughly a hundred and thirty claims.
        #[arg(long, default_value_t = 40)]
        batch_size: usize,
        /// Changing this draws a different sample. The same seed always draws the same one.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Share of each game's draw written in English. The rest is drawn from whatever
        /// else the corpus holds, so the model is trained on more than one language even
        /// though reports default to English.
        #[arg(long, default_value_t = 0.7)]
        english: f64,
        /// Where to write the sets. Each game gets a directory under it.
        #[arg(long, default_value = "reference/claims")]
        to: PathBuf,
        /// Name this draw as something other than the random one, which puts it in its own
        /// directory beside the random draw and marks every review with it. A draw that chose
        /// its reviews by anything but chance is not a sample of the corpus: `--english 0`
        /// makes a set that says nothing about what share of a corpus is written in Chinese,
        /// and adding it to the random draw would quietly change what every prevalence figure
        /// is a figure about. Naming it keeps it trainable and keeps it out of those.
        #[arg(long, default_value = "random")]
        subset: String,
    },

    /// Draw the claims the reader would not answer, for a labeller to teach it on.
    ///
    /// A random draw spends most of its budget on claims the model already reads correctly.
    /// Once a reader exists, the claims it abstains on are worth several times a random claim
    /// to label. What that buys is a better model and never a better measurement: the set is
    /// marked `declined` so no prevalence figure ever counts it, and only games the model is
    /// allowed to learn from may be drawn, because a held-out game taught from is not held out.
    Declined {
        /// Steam app IDs to draw from. Each must be a game the reader trains on.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads and their readings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Claims to draw from each game.
        #[arg(long, default_value_t = 300)]
        claims: usize,
        /// Reviews per batch file.
        #[arg(long, default_value_t = 40)]
        batch_size: usize,
        /// Changing this draws a different sample. The same seed always draws the same one.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
    },

    /// Draw claims that look like the subjects the labelled set has fewest labels for.
    ///
    /// A random draw lands on the distribution the corpus already has, and the reader's own
    /// uncertainty cannot point at the rarest subjects either: with a few dozen `licensing`
    /// claims behind it, it does not know the subject is there. So the claims are found by
    /// their words, with a keyword list per rare subject, or by `--by-neighbour`. Marked
    /// `keyword` or `retrieved`, which trains the model and measures nothing.
    RareClaims {
        /// Steam app IDs to draw from. Each must be a game the reader trains on.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads and their readings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Claims to draw from each game.
        #[arg(long, default_value_t = 200)]
        claims: usize,
        /// Reviews per batch file.
        #[arg(long, default_value_t = 40)]
        batch_size: usize,
        /// Changing this draws a different sample. The same seed always draws the same one.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// Search with the labelled claims instead of with words. Every labelled claim of a
        /// rare subject is embedded and the corpus is walked for its nearest neighbours, which
        /// finds the paraphrases no keyword list has and crosses languages a keyword list
        /// cannot. Costs a forward pass over the corpus per game and lands in `retrieved/`.
        #[arg(long)]
        by_neighbour: bool,
        /// Which encoder to search with, when `--by-neighbour`.
        #[arg(long, default_value = "gte-base")]
        model: Model,
        /// Which build of the encoder to run, when `--by-neighbour`.
        #[arg(long, default_value = "fp16")]
        precision: Precision,
        /// Where the encoder is cached. Defaults to the platform cache directory.
        #[arg(long)]
        model_dir: Option<PathBuf>,
        /// Claims per forward pass, when `--by-neighbour`.
        #[arg(long, default_value_t = 256)]
        embed_batch: usize,
        /// Draw for these subjects only. With `--by-neighbour` the rest still vote against,
        /// so a draw for `licensing` alone is a draw for `licensing` and not for whatever
        /// else is rare. With keywords the other lists are simply not matched. Which subjects
        /// are worth a draw is a measurement that moves, and `steamgauge measure-claims` is
        /// what says which they are today.
        #[arg(long, num_args = 1..)]
        only: Vec<String>,
    },

    /// Score stored readings against a claim reference set.
    MeasureClaims {
        /// Steam app IDs to score. Each is reported separately, because a model that reads
        /// one game well and another badly is not a model with one accuracy.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// Which labels to score against, as a directory inside each set: `gold/<name>` for
        /// the ones a person adjudicated, `second` for the second labeller's. The set's own
        /// labels by default. Only a gold figure may be called accuracy. The rest are
        /// agreement.
        #[arg(long)]
        labels: Option<String>,
    },

    /// Draw the share of a labelled set that a second labeller should read.
    ///
    /// A set labelled once cannot say how reliable it is. This writes the same reviews again,
    /// as fresh batches with no labels in them, for a different labeller to work from blind.
    SecondOpinion {
        /// Steam app IDs to draw a second opinion on. Every labelled set when none are named.
        #[arg(num_args = 0..)]
        app_ids: Vec<u32>,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// Share of each set to read again. Drawing again with a larger share grows a reading
        /// that exists: the reviews already read stay in it and only the rest are handed out.
        #[arg(long, default_value_t = 0.1)]
        share: f64,
        /// Reviews per batch, as with the first draw.
        #[arg(long, default_value_t = 35)]
        batch_size: usize,
        /// Changing this asks about different reviews. The same seed asks about the same ones.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Which draw to read again, for the teaching sets that live in their own
        /// subdirectory. The game's random draw by default.
        #[arg(long)]
        subset: Option<String>,
        /// Directory inside the set to write the fresh batches into, which is also where the
        /// reading will be ingested. A set can hold several independent readings, one per
        /// labeller. Naming them keeps one labeller's answers apart from another's.
        #[arg(long, default_value = "second")]
        into: String,
    },

    /// Draw the reviews of a game least like each other, to find subjects the fixed taxonomy
    /// lacks.
    ///
    /// A random sample is mostly "great game", because that is what a corpus mostly is. This
    /// draws by farthest-point traversal over the stored vectors instead, so each review says
    /// something the others do not. What reads the handout and names the subjects is a
    /// separate step. This is the sample it reads.
    Distinct {
        /// Steam app ID whose newest download to draw from.
        app_id: u32,
        /// Directory holding the download and its embeddings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// How many reviews to draw.
        #[arg(long, default_value_t = 120)]
        count: usize,
        /// Changing this draws a different pool. The same seed draws the same reviews.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Where to write the handout. Defaults to reference/distinct/<app id>.json.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Check a returned list of induced subjects against the reviews they were drawn from, and
    /// keep the ones those reviews support.
    ///
    /// A model asked for subjects will produce subjects. What makes them a finding rather
    /// than a list is the reviews behind each one, so a subject naming reviews the handout
    /// never held, or fewer than three, is refused and says why.
    IngestInduced {
        /// Steam app ID the subjects were induced for.
        app_id: u32,
        /// The returned JSON: an object with `induced_by` and a `subjects` array.
        #[arg(long)]
        from: PathBuf,
        /// The seed the handout was drawn with, recorded so the same draw can be rebuilt.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// The handout the model read. Defaults to reference/distinct/<app id>.json.
        #[arg(long)]
        handout: Option<PathBuf>,
        /// Where to write the surviving subjects. Defaults to reference/induced/<app id>.json.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Compare two labellings of the same claims, field by field.
    CompareLabels {
        /// Steam app IDs to compare. Every set with a second opinion when none are named.
        #[arg(num_args = 0..)]
        app_ids: Vec<u32>,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// Which reading to compare the set's own labels against, as a directory inside each
        /// set. Two labellers who read different shares of a set produce different figures,
        /// so the answer is only meaningful beside the name of the reading it came from.
        #[arg(long, default_value = "second")]
        labels: String,
        /// Which labels the reading is compared with, as a directory inside each set: the set's
        /// own by default, `gold/<name>` for a person's, so `--base gold/one --labels gold/two`
        /// says how often two people answer a claim alike.
        #[arg(long)]
        base: Option<String>,
    },

    /// Score the reader against a label two labellers both reached, and say how often they
    /// reached one at all.
    ///
    /// A model cannot be more right than its labels are. Against one labeller it scores
    /// about eighty per cent, which reads like a score out of a hundred and is not: two
    /// labellers agree with each other about eighty-seven per cent of the time, so that is
    /// what there is to win. This prints both over one set of claims, and the claims the two
    /// labellers split on separately, since there is no single right answer on those.
    Ceiling {
        /// Steam app IDs to score. Every set with a second opinion when none are named.
        #[arg(num_args = 0..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads and their readings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
    },

    /// Draw the claims of a labelled set that a revision of the sheet puts back in question.
    ///
    /// A taxonomy revision does not invalidate a set: every subject that survives it means
    /// what it meant. What it moves is boundaries, and only claims near a moved one can
    /// change. A claim about a subject the sheet has just learned to name almost always says
    /// its name, so naming the words finds the slice: eight games of "modding" sat under
    /// `content` and `updates` and not one of them failed to use the word.
    Revisit {
        /// Words that put a claim back in question. A claim using any of them is drawn. Left
        /// out, every claim under the subjects named is drawn, which is what a revision that
        /// narrows a row rather than naming a new one puts back in question.
        #[arg(long, num_args = 1..)]
        words: Vec<String>,
        /// Only claims currently filed under these subjects. A rule moves a boundary between
        /// two rows, and a claim on neither side of it cannot cross. Every subject when none
        /// are named.
        #[arg(long, num_args = 1..)]
        subjects: Vec<String>,
        /// Steam app IDs to draw from. Every labelled set when none are named.
        #[arg(num_args = 0..)]
        app_ids: Vec<u32>,
        /// Where the claim reference sets live. A claim this build no longer cuts in the
        /// review's kept text is not asked again, as the training export does not keep it.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// Reviews per batch file.
        #[arg(long, default_value_t = 40)]
        batch_size: usize,
    },

    /// Merge revisited labels back. Only the claims that were asked about are replaced.
    IngestRevisit {
        /// Steam app ID whose labels are being revised.
        app_id: u32,
        /// Directory holding the returned label files, one JSON array per batch.
        #[arg(long)]
        from: PathBuf,
        /// Which labeller answered the revisit, as the model's own name.
        #[arg(long)]
        by: String,
        /// The reference set. Defaults to reference/claims/<app id>.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Merge returned claim labels into a reference set.
    IngestClaims {
        /// Steam app ID whose labels are being merged.
        app_id: u32,
        /// Directory holding the returned label files, one JSON array per batch.
        #[arg(long)]
        from: PathBuf,
        /// Which version of the category sheet the labeller was working from. Defaults to
        /// this build's. Name the older one when a revision landed while they were labelling:
        /// a label answers the sheet its labeller read, and no other.
        #[arg(long)]
        sheet: Option<String>,
        /// Which labeller wrote these labels, as the model's own name. Required, and not
        /// defaulted: the first set written by a second model is the one where a default
        /// would be wrong, and it is also the one nobody would think to check.
        #[arg(long)]
        by: String,
        /// The reference set. Defaults to reference/claims/<app id>.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Write the page a person adjudicates claims on, from the held-out games.
    ///
    /// Everything measured so far is a model agreeing with a model, which the docs say and
    /// which no citation can rest on. This draws two kinds of claim: a random sample with no
    /// answer shown, which is the only reading that produces an accuracy figure rather than a
    /// ratification, and the claims two labellers answered differently, with both answers
    /// shown, which settles a boundary rather than measuring one.
    Gold {
        /// Who answers the page: lowercase letters, digits and hyphens, as a GitHub handle is
        /// written. Every answer it exports carries the name, and `ingest-gold` files it under
        /// `gold/<name>` in each set, beside anyone else's answers to the same claims.
        #[arg(long = "for", value_parser = a_person)]
        person: String,
        /// Where the claim reference sets live. A label names a byte span of its review's kept
        /// text, and where this build's splitter no longer cuts a claim there, the claim the
        /// label was written about no longer exists and nobody is asked about it.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// The library whose readings `--acceptable` asks about.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Where to write the page. It holds review text, so it is never committed. The
        /// default sits beside the repository's other ignored artefacts.
        #[arg(long, default_value = "gold.html")]
        to: PathBuf,
        /// How many claims to draw blind.
        #[arg(long, default_value_t = 1000)]
        blind: usize,
        /// Which second reading to take the disagreements from, as a directory inside each set.
        /// The two readings decide what a person is asked about, so naming a different one asks
        /// a different question: `opus` is a second model over the whole set, `second` the
        /// tenth a second agent of the first model read.
        #[arg(long, default_value = "second")]
        labels: String,
        /// Which games' disagreements to include. The blind sample is always held out, because
        /// that is what makes it a measurement. A disagreement measures nothing and settles a
        /// boundary, and a boundary settled on one game is settled for every game.
        #[arg(long, default_value = "everywhere")]
        splits: SplitsFrom,
        /// Changing this draws a different blind sample. The same seed draws the same one.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Only ask about claims in these languages, repeated once per language. A person
        /// cannot adjudicate a language they do not read, and a question they cannot answer is
        /// worse than one never asked: it lands in the count and whatever they put is noise in
        /// the one label here allowed to be called truth. Restricting it makes the sample a
        /// random sample of those languages rather than of the corpus, and every figure from
        /// it has to say so.
        #[arg(long)]
        language: Vec<String>,
        /// Serve the page from this machine instead of writing it, so every answer lands on
        /// disk as it is made. Opened as a file, the page keeps answers in the browser and
        /// only the Export button gets them out, which puts a thousand questions of somebody's
        /// judgement behind a button they have to remember.
        #[arg(long)]
        serve: bool,
        /// Where the answers are written while serving. `ingest-gold` reads this file. Unless
        /// named, `gold-answers-<name>.json`, or `gold-acceptable-<name>.json` with
        /// `--acceptable`, because the page writes the whole file on every answer and one kind
        /// must not replace the other.
        #[arg(long)]
        answers: Option<PathBuf>,
        /// Port to serve on. 0 picks a free one.
        #[arg(long, default_value_t = 8731)]
        port: u16,
        /// Ask again about every gold answer that differs from the first labeller's, with the
        /// labellers' answers, the person's own and the sheet's rule for each in view. A cold
        /// reading says how often the labels agree with a person. This says why they differ:
        /// a rule accepted on sight was a miss and the label stands, a rule rejected is the
        /// one that has to change. The new answer replaces the old at the next ingest.
        #[arg(long)]
        rejudge: bool,
        /// Ask, for every gold answer the library's reader gave another subject for, whether
        /// that subject would also do. The gold answer stays what it is. The judgement is kept
        /// beside it, and it is what lets a reader be scored as right or acceptable rather
        /// than only as matching the one subject the person would have picked.
        #[arg(long, conflicts_with = "rejudge")]
        acceptable: bool,
        /// Ask only about disagreements on this boundary, written `difficulty/gameplay`, and
        /// repeated once per boundary. The blind sample is untouched: aiming that would make
        /// the accuracy figure a fact about the boundaries somebody chose. Four boundaries
        /// carry a third of every disagreement the two readings produce, and a sitting spent
        /// on those settles more of the sheet per question than one spread over all of them.
        #[arg(long, value_parser = a_boundary)]
        boundary: Vec<(String, String)>,
    },

    /// Merge adjudicated answers back, as the only labels in the set written by a person.
    IngestGold {
        /// The file the adjudication page exported.
        #[arg(long)]
        from: PathBuf,
        /// Where the claim reference sets live. An answer on a span this build no longer cuts
        /// in the review's kept text is not filed: a gold label on a claim the splitter has
        /// since joined to its neighbour is worse than a missing one, because it is scored as
        /// truth.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
    },

    /// Write every labelled claim, with its text, as JSONL for training.
    ///
    /// The file holds review text and is not for publishing. What gets published is the
    /// label set: ids, offsets and labels, which anyone can rehydrate with this tool.
    ExportTraining {
        /// Where the claim reference sets live. A label whose span this build no longer cuts in
        /// the review's kept text is not a label of anything the reader will be handed, and
        /// training on it teaches a string that cannot come back.
        #[arg(long, default_value = "reference/claims")]
        from: PathBuf,
        /// Where to write the JSONL.
        #[arg(long, default_value = "training/data/claims.jsonl")]
        to: PathBuf,
    },

    /// Write what the published dataset says about every labelled review, as JSONL.
    ///
    /// Everything Steam shows about a review except its words and its author: language, dates,
    /// whether it recommends, its votes, how it was bought, and the playtime shown on it. And
    /// the SHA-256 of the kept review text, the bytes every label's offsets count, so anyone who
    /// fetches the review from Steam can tell whether it is still that text. And where Steam's
    /// store had censored that text, which the web API returns uncensored. A review with no kept
    /// text is not written.
    ExportReviewFacts {
        /// Where the claim reference sets live. Every review any label names is written.
        #[arg(long, default_value = "reference/claims")]
        from: PathBuf,
        /// Directory holding the downloads.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Where to write the JSONL.
        #[arg(long)]
        to: PathBuf,
    },

    /// Write a draw of unlabelled claims, with their text, as JSONL for a labelling model to read.
    ///
    /// Reviews no reference set holds, from games the model trains on, in the numbers a
    /// labeller never could. A student learns a teacher's answers on them beside the
    /// labelled claims. The file holds review text and is not for publishing. Only games the
    /// model already learns from may be drawn: a held-out game's reviews, even unlabelled,
    /// carry what the teacher knows of it into the student, and the held-out figure would stop
    /// being about a game nobody trained on.
    ExportPool {
        /// Steam app IDs to draw from. Each must be a game the reader trains on.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Reviews to draw from each game.
        #[arg(long, default_value_t = 2000)]
        reviews: usize,
        /// Share of each game's draw written in English, as the reference draws set it.
        #[arg(long, default_value_t = 0.7)]
        english: f64,
        /// Changing this draws a different pool. Not the reference draws' seed, so the two
        /// overlap only by chance, and what overlaps is left out anyway.
        #[arg(long, default_value_t = 11)]
        seed: u64,
        /// Where the reference sets live, whose reviews are left out of the pool.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
        /// Where to write the JSONL.
        #[arg(long, default_value = "training/data/pool.jsonl")]
        to: PathBuf,
    },

    /// Ask the store whether each game is played only in a VR headset, and keep the answer
    /// beside its download and its reference sets.
    ///
    /// The one thing about a game the labeller and the reader are both told. `read` asks for a
    /// game that has no answer yet. This fills in every game at once.
    StoreFacts {
        /// Steam app IDs. Every downloaded and every labelled game when none are named.
        #[arg(num_args = 0..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Where the claim reference sets live.
        #[arg(long, default_value = "reference/claims")]
        reference: PathBuf,
    },

    /// Read every claim in each game's newest download with the reader.
    Read {
        /// Steam app IDs to read.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Reader size, `small` or `standard`. Defaults to the largest the graphics card has
        /// room for, or `small` without a card.
        #[arg(long)]
        reader: Option<String>,
        /// Directory holding `model.onnx`, `tokenizer.json` and `reader.json`, used in place of
        /// the size's own.
        #[arg(long)]
        model: Option<PathBuf>,
        /// Claims per batch. Lower it on a card with less than 2.5 GB of memory free.
        #[arg(long, default_value_t = steamgauge_core::read::DEFAULT_READ_BATCH)]
        batch_size: usize,
        /// Count only reviews written in this language.
        #[arg(long)]
        language: Option<String>,
        /// How many of the reviews Steam shows first count as most helpful.
        #[arg(long, default_value_t = steamgauge_core::capture::DEFAULT_TOP_HELPFUL)]
        top_helpful: usize,
        /// How closely to read. `shallow` is faster.
        #[arg(long, default_value = "deep")]
        depth: Reading,
        /// The share of the graphics card's time the read may take, above 0 and at most 1.
        /// Lower it when other work needs the card. The results stay the same.
        #[arg(long, default_value_t = 1.0, value_parser = card_share)]
        card_share: f64,
        /// Read every claim again. Without it, a game the same reader read before has only its
        /// new and edited reviews read.
        #[arg(long)]
        afresh: bool,
    },

    /// Count games again from their saved readings, without the reader.
    ///
    /// Use it when only the counting has changed, since it skips the hours a read takes.
    /// Refused where this build splits reviews differently from the build that read them, or
    /// another reader read them.
    Recount {
        /// Steam app IDs to count again.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads and their readings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// The reader size that read them, `small` or `standard`. Defaults to the one `read`
        /// would choose on this machine.
        #[arg(long)]
        reader: Option<String>,
        /// Directory holding the `reader.json` of the reader that read them, in place of the
        /// size's own.
        #[arg(long)]
        model: Option<PathBuf>,
        /// How many of the reviews Steam shows first count as most helpful.
        #[arg(long, default_value_t = steamgauge_core::capture::DEFAULT_TOP_HELPFUL)]
        top_helpful: usize,
    },

    /// Write a self-contained HTML page of what the reading found.
    Report {
        /// Steam app IDs to report on. Several become one page, a section each.
        #[arg(required = true, num_args = 1..)]
        app_ids: Vec<u32>,
        /// Directory holding the downloads and their readings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// Where to write the page.
        #[arg(long, default_value = "steamgauge-report.html")]
        to: PathBuf,
        /// Claims quoted per subject, as the evidence behind its rate.
        #[arg(long, default_value_t = steamgauge_core::report::DEFAULT_EXAMPLES)]
        examples: usize,
        /// Changing this quotes different claims. The same seed always quotes the same ones.
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },

    /// Write a read game's data as CSV and JSON, for a spreadsheet or your own analysis.
    ///
    /// The folder holds the files the window's "Export data" saves: `subjects`, `months`, `points`
    /// and `updates`, each as CSV and JSON. Its `README.txt` says what every column holds.
    ///
    /// The CSV is UTF-8 with a byte order mark. A text that starts like a spreadsheet formula
    /// gets a ' in front of it in the CSV only.
    ExportData {
        /// Steam app ID of a read game.
        app_id: u32,
        /// Directory holding the downloads and their readings.
        #[arg(short, long, default_value = "data")]
        out: PathBuf,
        /// The folder to make. Refused where anything is there already.
        #[arg(long)]
        to: PathBuf,
    },

    /// Update this copy to the newest release, as Update now does in the window.
    ///
    /// Only a release whose build provenance verifies is installed. A package install asks for
    /// the system password. The window does not open afterwards.
    Update,

    /// Let a Model Context Protocol client steer the app, over standard input and output.
    ///
    /// The client starts this command. The tools answer only while the app's window is open.
    /// `connect` adds this command to a client's configuration.
    Mcp,

    /// List the MCP clients `connect` knows, whether each is installed, and whether it starts
    /// this copy.
    Clients,

    /// Add this copy to an MCP client's configuration, so the client starts it.
    ///
    /// Only the app's own entry changes. A file that does not parse is left alone. Any other
    /// client takes the command `<this program> mcp` in its own settings.
    Connect {
        /// The client, as `clients` lists it.
        client: String,
    },

    /// Remove the app's entry from an MCP client's configuration.
    Disconnect {
        /// The client, as `clients` lists it.
        client: String,
    },

    /// Write the category sheet labellers work from, generated from the taxonomy.
    ///
    /// Separate from `sample-claims` because a boundary rule can change without anything
    /// needing to be drawn again, and regenerating the sheet should never mean redrawing a
    /// sample.
    Brief {
        /// Where to write it. Both sheets are written when this is a directory.
        #[arg(long, default_value = "reference")]
        to: PathBuf,
    },
}

impl Command {
    /// The library the command works in, for the commands that work in one.
    fn library(&self) -> Option<&Path> {
        match self {
            Self::Crawl { out, .. }
            | Self::Sweep { out, .. }
            | Self::Embed { out, .. }
            | Self::SampleClaims { out, .. }
            | Self::Declined { out, .. }
            | Self::RareClaims { out, .. }
            | Self::MeasureClaims { out, .. }
            | Self::Distinct { out, .. }
            | Self::Ceiling { out, .. }
            | Self::Gold { out, .. }
            | Self::ExportReviewFacts { out, .. }
            | Self::ExportPool { out, .. }
            | Self::StoreFacts { out, .. }
            | Self::Read { out, .. }
            | Self::Recount { out, .. }
            | Self::Report { out, .. }
            | Self::ExportData { out, .. } => Some(out),
            Self::SecondOpinion { .. }
            | Self::IngestInduced { .. }
            | Self::CompareLabels { .. }
            | Self::IngestRevisit { .. }
            | Self::IngestClaims { .. }
            | Self::Revisit { .. }
            | Self::IngestGold { .. }
            | Self::ExportTraining { .. }
            | Self::Update
            | Self::Mcp
            | Self::Clients
            | Self::Connect { .. }
            | Self::Disconnect { .. }
            | Self::Brief { .. } => None,
        }
    }
}

/// Brings the library to the current format before a command reads it, as the app does when
/// it opens, and says on stderr what that changed.
fn bring_library(library: &Path) -> Result<()> {
    let brought = steamgauge_core::current_format::bring_library(library)?;
    for snapshot in &brought.keyed {
        eprintln!(
            "{}: readings given the text each answer was read from",
            snapshot.display()
        );
    }
    for snapshot in &brought.renamed {
        eprintln!(
            "{}: held-out figure moved to its current name",
            snapshot.display()
        );
    }
    for snapshot in &brought.dated {
        eprintln!("{}: reading given the day it was read", snapshot.display());
    }
    for (snapshot, why) in &brought.removed {
        eprintln!(
            "{}: reading removed, read the game again: {why}",
            snapshot.display()
        );
    }
    for snapshot in &brought.named {
        eprintln!(
            "{}: search vectors, themes and paragraph recorded by their model's files",
            snapshot.display()
        );
    }
    for (snapshot, failed) in &brought.failed {
        eprintln!(
            "{}: left in an earlier format: {failed}",
            snapshot.display()
        );
    }
    Ok(())
}

/// The command line as clap builds it, for the documentation's reference.
pub(crate) fn command() -> clap::Command {
    let command = <Cli as clap::CommandFactory>::command();
    let listed = |measuring: bool| {
        command
            .get_subcommands()
            .filter(|sub| !sub.is_hide_set() && MEASURING.contains(&sub.get_name()) == measuring)
            .map(|sub| {
                (
                    sub.get_name().to_owned(),
                    sub.get_about().map_or_default(ToString::to_string),
                )
            })
            .collect::<Vec<_>>()
    };
    let mut everyday = listed(false);
    everyday.push((
        "help".to_owned(),
        "Print this message or the help of the given subcommand(s)".to_owned(),
    ));
    let measuring = listed(true);
    let width = everyday
        .iter()
        .chain(&measuring)
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    let lines = |commands: &[(String, String)]| {
        commands
            .iter()
            .map(|(name, about)| format!("  {name:<width$}{about}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let template = format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\nCommands:\n{}\n\n\
         {MEASURING_HEADING}:\n{}\n\nOptions:\n{{options}}{{after-help}}",
        lines(&everyday),
        lines(&measuring)
    );
    command.help_template(template)
}

/// The command asked for. Arguments that name none print the help and exit, as `--help` does.
/// A bare `steamgauge` never gets here: it opens the window.
fn asked() -> Command {
    let matches = command().get_matches();
    let asked = Cli::from_arg_matches(&matches)
        .unwrap_or_else(|error| error.exit())
        .command;
    #[expect(
        clippy::exit,
        reason = "no subcommand ends the program with help, as clap does"
    )]
    asked.unwrap_or_else(|| std::process::exit(command().print_help().map_or(1, |()| 0)))
}

/// A crawl resumes what it finds on disk unless it is told to start over.
const fn crawl_options(
    out: PathBuf,
    concurrency: usize,
    shard_target: u64,
    restart: bool,
) -> CrawlOptions {
    CrawlOptions {
        out_dir: out,
        concurrency,
        shard_target,
        resume: !restart,
    }
}

/// What a read is asked to do, from the flags it was given.
fn read_options(
    out: PathBuf,
    top_helpful: usize,
    batch_size: usize,
    language: Option<String>,
    depth: Reading,
    card_share: f64,
    afresh: bool,
) -> steamgauge_core::read::ReadOptions {
    steamgauge_core::read::ReadOptions {
        out_dir: out,
        top_helpful,
        batch_size,
        language,
        depth: depth.into(),
        card_share,
        afresh,
        ..steamgauge_core::read::ReadOptions::default()
    }
}

pub(crate) async fn run() -> Result<()> {
    let command = asked();
    command.library().map_or(Ok(()), bring_library)?;
    if let Some(done) = reference_work(&command) {
        return done;
    }
    match command {
        Command::Crawl {
            app_id,
            out,
            pace_ms,
            concurrency,
            shard_target,
            restart,
        } => {
            let options = crawl_options(out, concurrency, shard_target, restart);
            run_crawl(app_id, &options, Duration::from_millis(pace_ms)).await
        }
        Command::Sweep {
            app_id,
            out,
            pace_ms,
        } => run_sweep(app_id, &out, Duration::from_millis(pace_ms)).await,
        Command::StoreFacts {
            app_ids,
            out,
            reference,
        } => run_store_facts(&app_ids, &out, &reference).await,
        Command::Read {
            app_ids,
            out,
            reader,
            model,
            batch_size,
            language,
            top_helpful,
            depth,
            card_share,
            afresh,
        } => {
            let model_dir = ready_to_read(reader.as_deref(), model, &app_ids, &out).await?;
            let options = read_options(
                out,
                top_helpful,
                batch_size,
                language,
                depth,
                card_share,
                afresh,
            );
            run_read(&app_ids, &model_dir, &options)
        }
        Command::Recount {
            app_ids,
            out,
            reader,
            model,
            top_helpful,
        } => {
            let model_dir = match model {
                Some(dir) => dir,
                None => reader_size(reader.as_deref())?.home(),
            };
            run_recount(&app_ids, &out, &model_dir, top_helpful)
        }
        Command::ExportTraining { from, to } => run_export_training(&from, &to),
        Command::ExportReviewFacts { from, out, to } => run_export_review_facts(&from, &out, &to),
        Command::ExportPool {
            app_ids,
            out,
            reviews,
            english,
            seed,
            reference,
            to,
        } => run_export_pool(&app_ids, &out, reviews, english, seed, &reference, &to),
        Command::Report {
            app_ids,
            out,
            to,
            examples,
            seed,
        } => run_report(&app_ids, &out, &to, examples, seed),
        Command::ExportData { app_id, out, to } => run_export_data(app_id, &out, &to),
        Command::Update => run_update().await,
        Command::Mcp => crate::mcp::bridge().await,
        Command::Clients => run_clients(),
        Command::Connect { client } => run_connect(&client),
        Command::Disconnect { client } => run_disconnect(&client),
        other => encoder_work(other).await,
    }
}

/// The commands that load an encoder, which on a first run is a download.
async fn encoder_work(command: Command) -> Result<()> {
    match command {
        Command::RareClaims {
            app_ids,
            out,
            claims,
            batch_size,
            reference,
            by_neighbour: true,
            model,
            precision,
            model_dir,
            embed_batch,
            only,
            ..
        } => {
            run_rare_claims_by_neighbour(
                &app_ids,
                &out,
                claims,
                batch_size,
                &reference,
                NeighbourDraw {
                    model_dir,
                    encoder: model.into(),
                    precision: precision.into(),
                    embed_batch,
                    only,
                },
            )
            .await
        }
        Command::Embed {
            app_id,
            out,
            batch_size,
            model,
            model_dir,
            precision,
            unit,
        } => {
            run_embed(
                app_id,
                &out,
                batch_size,
                model_dir,
                model.into(),
                precision.into(),
                unit.into(),
            )
            .await
        }
        // Every reference-set command was answered above. A fresh arm here is one that
        // reference_work does not know about.
        Command::SampleClaims { .. }
        | Command::Declined { .. }
        | Command::RareClaims { .. }
        | Command::IngestClaims { .. }
        | Command::Revisit { .. }
        | Command::IngestRevisit { .. }
        | Command::Gold { .. }
        | Command::IngestGold { .. }
        | Command::MeasureClaims { .. }
        | Command::SecondOpinion { .. }
        | Command::CompareLabels { .. }
        | Command::Ceiling { .. }
        | Command::Distinct { .. }
        | Command::IngestInduced { .. }
        | Command::Brief { .. } => unreachable!("reference_work answers every reference command"),
        Command::Crawl { .. }
        | Command::Sweep { .. }
        | Command::Read { .. }
        | Command::StoreFacts { .. }
        | Command::Recount { .. }
        | Command::ExportTraining { .. }
        | Command::ExportReviewFacts { .. }
        | Command::ExportPool { .. }
        | Command::Report { .. }
        | Command::ExportData { .. }
        | Command::Update
        | Command::Mcp
        | Command::Clients
        | Command::Connect { .. }
        | Command::Disconnect { .. } => {
            unreachable!("run answers every command that needs no encoder")
        }
    }
}

/// The commands that build and check reference sets, none of which touch the network.
///
/// Kept apart from the crawling and reading commands because there are many of them, they
/// share nothing with the others, and a dispatcher that grows one arm per command stops
/// being readable at about this many.
fn reference_work(command: &Command) -> Option<Result<()>> {
    Some(match command {
        Command::SampleClaims {
            app_ids,
            out,
            reviews,
            batch_size,
            seed,
            english,
            to,
            subset,
        } => run_sample_claims(
            app_ids,
            out,
            &Draw {
                reviews: *reviews,
                batch_size: *batch_size,
                seed: *seed,
                english: *english,
                to,
                subset,
            },
        ),
        Command::Declined {
            app_ids,
            out,
            claims,
            batch_size,
            seed,
            reference,
        } => run_declined(app_ids, out, *claims, *batch_size, *seed, reference),
        Command::RareClaims {
            app_ids,
            out,
            claims,
            batch_size,
            seed,
            reference,
            only,
            by_neighbour: false,
            ..
        } => run_rare_claims_by_keyword(app_ids, out, *claims, *batch_size, *seed, reference, only),
        Command::Revisit {
            words,
            subjects,
            app_ids,
            reference,
            batch_size,
        } => run_revisit(words, subjects, app_ids, reference, *batch_size),
        Command::Gold {
            person,
            reference,
            out,
            to,
            blind,
            labels,
            splits,
            seed,
            language,
            serve,
            answers,
            port,
            rejudge,
            acceptable,
            boundary,
        } => run_gold(
            reference,
            out,
            &Asking {
                person,
                blind: *blind,
                splits: (*splits).into(),
                seed: *seed,
                languages: language,
                reading: labels,
                rejudge: *rejudge,
                acceptable: *acceptable,
                boundaries: boundary,
            },
            if *serve {
                Delivery::Served {
                    answers: answers
                        .clone()
                        .unwrap_or_else(|| answers_file(*acceptable, person)),
                    port: *port,
                }
            } else {
                Delivery::Written(to)
            },
        ),
        Command::Distinct {
            app_id,
            out,
            count,
            seed,
            to,
        } => run_distinct(*app_id, out, *count, *seed, to.clone()),
        Command::Brief { to } => run_brief(to),
        _ => return labelled_work(command),
    })
}

/// The commands that take a labeller's answers back, and the ones that score them.
///
/// Split from the draws above only because one dispatcher holding both stopped being
/// readable, and the line between them is the labeller: everything above puts claims in front
/// of one, everything here reads what came back.
fn labelled_work(command: &Command) -> Option<Result<()>> {
    Some(match command {
        Command::IngestClaims {
            app_id,
            from,
            sheet,
            by,
            to,
        } => run_ingest_claims(*app_id, from, sheet.as_deref(), by, to.clone()),
        Command::IngestRevisit {
            app_id,
            from,
            by,
            to,
        } => run_ingest_revisit(*app_id, from, by, to.clone()),
        Command::IngestGold { from, reference } => run_ingest_gold(from, reference),
        Command::IngestInduced {
            app_id,
            from,
            seed,
            handout,
            to,
        } => run_ingest_induced(*app_id, from, *seed, handout.clone(), to.clone()),
        Command::MeasureClaims {
            app_ids,
            out,
            reference,
            labels,
        } => run_measure_claims(app_ids, out, reference, labels.as_deref()),
        Command::SecondOpinion {
            app_ids,
            reference,
            share,
            batch_size,
            seed,
            subset,
            into,
        } => run_second_opinion(
            app_ids,
            reference,
            *share,
            *batch_size,
            *seed,
            subset.as_deref(),
            into,
        ),
        Command::CompareLabels {
            app_ids,
            reference,
            labels,
            base,
        } => run_compare_labels(app_ids, reference, base.as_deref(), labels),
        Command::Ceiling {
            app_ids,
            out,
            reference,
        } => run_ceiling(app_ids, out, reference),
        _ => return None,
    })
}

fn run_ingest_induced(
    app_id: u32,
    from: &Path,
    seed: u64,
    handout: Option<PathBuf>,
    to: Option<PathBuf>,
) -> Result<()> {
    let handout = handout.unwrap_or_else(|| {
        PathBuf::from("reference")
            .join("distinct")
            .join(format!("{app_id}.json"))
    });
    let drawn: Vec<steamgauge_core::diverse::Handout> =
        serde_json::from_slice(&std::fs::read(&handout).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!(
                    "no handout at {}; run `steamgauge distinct {app_id}` first",
                    handout.display()
                )
            } else {
                anyhow::Error::from(error).context(format!("{} cannot be read", handout.display()))
            }
        })?)?;
    let ids: Vec<String> = drawn.into_iter().map(|review| review.review_id).collect();

    let returned: steamgauge_core::induced::Returned =
        serde_json::from_slice(&std::fs::read(from)?)?;
    let (kept, refused) = steamgauge_core::induced::check(&returned, &ids);
    println!("app          {app_id}");
    println!("induced by   {}", returned.induced_by);
    println!("handout      {} reviews", thousands(ids.len() as u64));
    println!(
        "kept         {} of {} subjects",
        thousands(kept.len() as u64),
        thousands(returned.subjects.len() as u64)
    );
    for subject in &kept {
        println!(
            "  {:<24} {:>3} reviews  {}",
            subject.id,
            thousands(subject.evidence.len() as u64),
            subject.label
        );
    }
    if !refused.is_empty() {
        println!("refused");
        for why in &refused {
            println!("  {:<24} {}", why.id, why.reason);
        }
    }

    let path = to.unwrap_or_else(|| steamgauge_core::induced::default_path(app_id));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let survived = steamgauge_core::induced::InducedSet {
        app_id,
        seed,
        handout_size: ids.len(),
        induced_by: returned.induced_by,
        subjects: kept,
    };
    steamgauge_core::whole_file::write(&path, &serde_json::to_vec_pretty(&survived)?)?;
    println!("written to   {}", path.display());
    Ok(())
}

fn run_report(app_ids: &[u32], out: &Path, to: &Path, examples: usize, seed: u64) -> Result<()> {
    // Every game before any of them: a page of six corpora that dies on the sixth has read
    // five of them and quoted a thousand reviews to say what one look would have said.
    for &app_id in app_ids {
        steamgauge_core::embed::latest_snapshot(out, app_id)?;
    }
    let options = steamgauge_core::report::ReportOptions {
        out_dir: out.to_path_buf(),
        examples,
        seed,
    };
    let report = steamgauge_core::report::build(app_ids, &options)?;
    let page = steamgauge_core::html::render(&report);
    std::fs::write(to, page.as_bytes())?;

    println!("report      {}", to.display());
    println!("  games      {}", thousands(report.apps.len() as u64));
    println!("  size       {} KB", thousands(page.len() as u64 / 1024));
    for app in &report.apps {
        let quoted: usize = app.examples.iter().map(|(_, e)| e.len()).sum();
        println!(
            "  {:<10} {} reviews, {} claims, {} quoted",
            app.app_id(),
            thousands(app.reading.reviews),
            thousands(app.reading.claims),
            thousands(quoted as u64)
        );
    }
    println!(
        "\nSelf-contained: open it from disk, send it as one file, print it. Nothing in it is\n\
         fetched from anywhere, and no review left this machine to produce it."
    );
    Ok(())
}

fn run_export_data(app_id: u32, out: &Path, to: &Path) -> Result<()> {
    let mut told = Instant::now();
    let exported = steamgauge_core::export::game(
        out,
        app_id,
        to,
        &std::sync::atomic::AtomicBool::new(false),
        |walked, of| {
            if is_time_to_tell(told.elapsed()) {
                eprintln!(
                    "  points    {} of {} reviews walked",
                    thousands(walked),
                    thousands(of)
                );
                told = Instant::now();
            }
        },
    )?;
    println!("data        {}", exported.folder.display());
    println!("  points     {}", thousands(exported.points));
    if let Some(line) = left_out_line(exported.left_out) {
        println!("{line}");
    }
    println!(
        "\nsubjects, months, points and updates, each as .csv and .json, and a README.txt saying\n\
         what every column holds."
    );
    Ok(())
}

/// The line about points an export left out, said only where there were some.
fn left_out_line(left_out: u64) -> Option<String> {
    (left_out > 0).then(|| {
        format!(
            "  left out   {} points of reviews edited since they were read",
            thousands(left_out)
        )
    })
}

/// Each client as its id, its name and where it stands, the first two padded to the longest of
/// their column and two spaces over.
fn client_lines(rows: &[(&str, &str, String)]) -> Vec<String> {
    let widest =
        |field: fn(&(&str, &str, String)) -> usize| rows.iter().map(field).max().unwrap_or(0) + 2;
    let (ids, names) = (
        widest(|(id, ..)| id.chars().count()),
        widest(|(_, name, _)| name.chars().count()),
    );
    rows.iter()
        .map(|(id, name, state)| format!("{id:<ids$}{name:<names$}{state}"))
        .collect()
}

fn run_clients() -> Result<()> {
    use crate::clients::{self, Folders, Launch, State};

    let folders = Folders::of_this_user()?;
    let launch = Launch::this_copy()?;
    let mut rows = Vec::new();
    for client in clients::CLIENTS {
        let state = match clients::state(client, &folders, &launch) {
            State::Absent => "not on this computer".to_owned(),
            State::Installed => "not added".to_owned(),
            State::Added => "starts this copy".to_owned(),
            State::Elsewhere { command } => format!("starts {command}"),
            State::Unreadable { reason } => format!("configuration does not parse: {reason}"),
        };
        rows.push((client.id, client.name, state));
    }
    for line in client_lines(&rows) {
        println!("{line}");
    }
    println!(
        "\nAny other MCP client takes this command in its own settings:\n  {}",
        launch.line()
    );
    Ok(())
}

fn run_connect(id: &str) -> Result<()> {
    use crate::clients::{self, Added, Folders, Launch};

    let client = clients::by_id(id)?;
    match clients::add(client, &Folders::of_this_user()?, &Launch::this_copy()?)? {
        Added::Written(file) => println!("added       to {}", file.display()),
        Added::Replaced { file, was } => {
            println!("added       to {}, in place of {was}", file.display());
        }
        Added::Already(file) => println!("unchanged   {} starts this copy already", file.display()),
    }
    if let Some(then) = client.then {
        println!("\n{then}");
    }
    Ok(())
}

fn run_disconnect(id: &str) -> Result<()> {
    use crate::clients::{self, Folders, Removed};

    match clients::remove(clients::by_id(id)?, &Folders::of_this_user()?)? {
        Removed::Taken(file) => println!("removed     from {}", file.display()),
        Removed::NoEntry(file) => {
            println!("unchanged   {} has no entry for SteamGauge", file.display());
        }
    }
    Ok(())
}

/// How long a command works before it says how far it has got.
const TELLS_EVERY: Duration = Duration::from_secs(2);

/// Whether it is time to say how far a long step has got, `since` the last time it said.
fn is_time_to_tell(since: Duration) -> bool {
    since >= TELLS_EVERY
}

/// The line for a download that has got as far as `done` of `total` bytes, or none while it is
/// not yet time to say. The last chunk is always said, so a finished download ends on its size.
fn download_line(since_told: Duration, done: u64, total: Option<u64>) -> Option<String> {
    (is_time_to_tell(since_told) || total == Some(done)).then(|| match total {
        Some(total) => format!(
            "  download  {} of {} bytes",
            thousands(done),
            thousands(total)
        ),
        None => format!("  download  {} bytes", thousands(done)),
    })
}

/// Asks for the newest release itself rather than reading what the window last heard, so a copy
/// whose window has never opened is updated too.
async fn run_update() -> Result<()> {
    use steamgauge_core::{newer_version, self_update::Version};

    use crate::update::{self, Folders, Step, Then};

    let running = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let page = stand_in().map_or_else(
        || newer_version::LATEST.to_owned(),
        |origin| format!("{origin}/latest"),
    );
    let latest = newer_version::latest(&page)
        .await?
        .as_deref()
        .and_then(newer_version::version);
    let Some(version) = latest.filter(|latest| latest.cmp_precedence(&running).is_gt()) else {
        println!("SteamGauge {running} is the newest release");
        return Ok(());
    };
    let local = dirs::data_local_dir()
        .ok_or_else(|| anyhow::anyhow!("this system names no folder for the app's local data"))?
        .join(update::IDENTIFIER);

    println!("update      {running} to {version}");
    let mut told = Instant::now();
    let mut tell = |step: Step| match step {
        Step::Downloading { done, total } => {
            if let Some(line) = download_line(told.elapsed(), done, total) {
                eprintln!("{line}");
                told = Instant::now();
            }
        }
        Step::Verifying => println!("  verifying its build provenance"),
        Step::Installing => println!("  installing"),
    };
    match update::run(&Folders::under(&local), &version, false, &mut tell).await {
        Ok(Then::Exit) => {
            println!("\nThe setup program is installing {version} once this copy has closed.");
        }
        Ok(Then::Restart) => println!("\n{version} is installed and runs from the next start."),
        Err(stop) => match stop.file {
            Some(file) => anyhow::bail!(
                "{}. Nothing was installed; the verified file is {}",
                stop.why,
                file.display()
            ),
            None => anyhow::bail!("{}. Nothing was installed", stop.why),
        },
    }
    Ok(())
}

/// A share at one decimal, or a dash where there is none, for the commands that measure one
/// reader against another. Two readers less than a point apart must read differently, which the
/// whole points of [`percent`] would hide.
fn measured_share(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_owned(), |share| format!("{:.1}%", share * 100.0))
}

/// A part of a whole as a person reads it, or "n/a" where there is no whole.
#[expect(
    clippy::cast_precision_loss,
    reason = "counts of reviews are far below 2^53"
)]
fn part_of(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "n/a".to_owned();
    }
    percent(part as f64 / whole as f64)
}

/// What a draw is: how many reviews, of which languages, under which name.
struct Draw<'a> {
    reviews: usize,
    batch_size: usize,
    seed: u64,
    english: f64,
    to: &'a Path,
    subset: &'a str,
}

fn run_sample_claims(app_ids: &[u32], out: &Path, how: &Draw<'_>) -> Result<()> {
    let Draw {
        reviews,
        batch_size,
        seed,
        english,
        to,
        subset,
    } = *how;
    // A draw that chose its reviews by anything other than chance is not a sample of the
    // corpus, and every prevalence figure this project prints is taken over the ones that are.
    // So a named draw lands in its own directory beside the random one and says so on every
    // review, the same way the teaching draws do. The two are never added together.
    if subset != "random" && !steamgauge_core::claimset::TEACHING_SETS.contains(&subset) {
        anyhow::bail!(
            "`{subset}` is not a draw this build knows: {}",
            steamgauge_core::claimset::TEACHING_SETS.join(", ")
        );
    }
    let mut languages: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let (mut all_reviews, mut all_claims, mut all_batches) = (0, 0, 0);

    for &app_id in app_ids {
        let mut dir = to.join(app_id.to_string());
        if subset != "random" {
            dir = dir.join(subset);
        }
        let drawn = steamgauge_core::claimset::draw(
            out,
            app_id,
            reviews,
            english,
            seed,
            subset,
            &to.join(app_id.to_string()),
        )?;
        let report = steamgauge_core::claimset::write_set(&dir, &drawn, batch_size)?;
        for review in &drawn {
            *languages.entry(review.language.clone()).or_default() += 1;
        }
        all_reviews += report.reviews;
        all_claims += report.claims;
        all_batches += report.batches;
        println!(
            "{app_id:<9} {:>4} reviews  {:>5} claims  {:>3} batches  {:.2} per review",
            thousands(report.reviews as u64),
            thousands(report.claims as u64),
            thousands(report.batches as u64),
            report.per_review()
        );
    }

    let mut ranked: Vec<(String, usize)> = languages.into_iter().collect();
    ranked.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), name.clone()));

    println!("\ngames        {}", thousands(app_ids.len() as u64));
    println!("drawn        {} reviews", thousands(all_reviews as u64));
    println!("claims       {}", thousands(all_claims as u64));
    println!(
        "batches      {} under {}",
        thousands(all_batches as u64),
        to.display()
    );
    println!(
        "languages    {}",
        ranked
            .iter()
            .take(8)
            .map(|(name, count)| format!("{name} {}", thousands(*count as u64)))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

/// The review ids every label under one game's reference sets names, in any of its draws,
/// second readings or gold.
fn labelled_reviews(game: &Path) -> Result<std::collections::HashSet<String>> {
    let mut ids = std::collections::HashSet::new();
    let mut pending = vec![game.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|name| name == "labels.json") {
                let labels: Vec<serde_json::Value> =
                    serde_json::from_slice(&std::fs::read(&path)?)?;
                ids.extend(
                    labels
                        .iter()
                        .filter_map(|label| label.get("review_id")?.as_str().map(str::to_owned)),
                );
            }
        }
    }
    Ok(ids)
}

fn run_export_review_facts(from: &Path, captures: &Path, to: &Path) -> Result<()> {
    #[derive(serde::Serialize)]
    struct Line<'a> {
        app_id: u32,
        #[serde(flatten)]
        facts: &'a steamgauge_core::capture::ReviewFacts,
    }

    let mut games: Vec<u32> = std::fs::read_dir(from)?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    games.sort_unstable();
    let mut lines = String::new();
    let (mut written, mut missing) = (0_usize, 0_usize);
    for app_id in games {
        let wanted = labelled_reviews(&from.join(app_id.to_string()))?;
        if wanted.is_empty() {
            continue;
        }
        let snapshot = steamgauge_core::embed::latest_snapshot(captures, app_id)?;
        let found = steamgauge_core::capture::facts_for(&snapshot, &wanted)?;
        let kept = steamgauge_core::drawn_text::kept_facts(&from.join(app_id.to_string()), found)?;
        missing += wanted.len() - kept.len();
        for facts in &kept {
            lines.push_str(&serde_json::to_string(&Line { app_id, facts })?);
            lines.push('\n');
            written += 1;
        }
    }
    std::fs::write(to, lines)?;
    println!(
        "{} labelled reviews -> {}",
        thousands(written as u64),
        to.display()
    );
    if missing > 0 {
        println!(
            "{} labelled reviews are not in this machine's captures or have no kept text: \
             their facts and fingerprints are not written, and their labels cannot be checked \
             against a text",
            thousands(missing as u64)
        );
    }
    Ok(())
}

fn run_export_training(from: &Path, to: &Path) -> Result<()> {
    let report = steamgauge_core::claimset::export_training(from, to)?;
    Ok(say_training_export(&mut std::io::stdout(), &report, to)?)
}

/// What the training export wrote, then each kind of row it held back, said only where there
/// were some.
fn say_training_export(
    out: &mut impl std::io::Write,
    report: &steamgauge_core::claimset::ExportReport,
    to: &Path,
) -> std::io::Result<()> {
    writeln!(
        out,
        "{} labelled claims -> {}",
        thousands(report.written as u64),
        to.display()
    )?;
    if report.no_claim > 0 {
        writeln!(
            out,
            "{} rows held back for carrying no claim: an option nobody ticked, or a piece \
             with no word in it",
            thousands(report.no_claim as u64)
        )?;
    }
    if report.twice > 0 {
        writeln!(
            out,
            "{} claims two draws both handed out, folded into one row: the random draw's \
             answer, with the other kept beside it as a second reading",
            thousands(report.twice as u64)
        )?;
    }
    if report.recut > 0 {
        writeln!(
            out,
            "{} rows held back for naming bytes this build cuts no claim at: what they were \
             written about is not something the reader will ever be handed",
            thousands(report.recut as u64)
        )?;
    }
    print_other_words(out, report.other_words)?;
    if report.measured_on > 0 {
        writeln!(
            out,
            "{} teaching rows held back for sitting on {}, which the model is measured on \
             and never trains on",
            thousands(report.measured_on as u64),
            report
                .measured_on_games
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    Ok(())
}

/// Refuses to draw a teaching set from a game the model is measured on.
///
/// Every teaching draw is labelled and trained on, so drawing one from a validation or held-out
/// game turns the only honest measurement this project has into a number about claims the
/// model was shown.
fn refuse_held_back(app_ids: &[u32]) -> Result<()> {
    let held_back: Vec<u32> = app_ids
        .iter()
        .copied()
        .filter(|&app_id| {
            steamgauge_core::measure::role(app_id, steamgauge_core::measure::SPLIT_SEED)
                != steamgauge_core::measure::Role::Train
        })
        .collect();
    if held_back.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "{} {} held back from training, so teaching the model on {} would end the only \
         honest measurement this project has. Draw from a game the model already learns \
         from.",
        held_back
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        if held_back.len() == 1 { "is" } else { "are" },
        if held_back.len() == 1 { "it" } else { "them" }
    )
}

fn run_declined(
    app_ids: &[u32],
    out: &Path,
    claims: usize,
    batch_size: usize,
    seed: u64,
    reference: &Path,
) -> Result<()> {
    refuse_held_back(app_ids)?;

    let (mut reviews, mut asked, mut batches) = (0, 0, 0);
    for &app_id in app_ids {
        let dir = reference.join(app_id.to_string());
        let drawn = steamgauge_core::claimset::draw_declined(out, app_id, &dir, claims, seed)?;
        if drawn.is_empty() {
            println!("{app_id:<10} nothing declined that is not already labelled");
            continue;
        }
        let report =
            steamgauge_core::claimset::write_set(&dir.join("declined"), &drawn, batch_size)?;
        println!(
            "{:<10} {:>4} reviews {:>5} claims {:>3} batches",
            app_id,
            thousands(report.reviews as u64),
            thousands(report.claims as u64),
            thousands(report.batches as u64)
        );
        reviews += report.reviews;
        asked += report.claims;
        batches += report.batches;
    }

    if asked == 0 {
        anyhow::bail!("no declined claim to draw; read these games with a current reader first");
    }
    println!(
        "\ndrawn      {:>4} reviews {:>5} claims {:>3} batches",
        thousands(reviews as u64),
        thousands(asked as u64),
        thousands(batches as u64)
    );
    println!(
        "\nThese are claims the reader declined, so they are harder than a random claim and\n\
         the labeller is told nothing about that. Ingest each with `steamgauge ingest-claims\n\
         <app id> --from <dir> --by <model> --to {}/<app id>/declined`.\n\
         Every row lands as subset `declined`, which trains the model and measures nothing.",
        reference.display()
    );
    Ok(())
}

fn run_export_pool(
    app_ids: &[u32],
    out: &Path,
    reviews: usize,
    english: f64,
    seed: u64,
    reference: &Path,
    to: &Path,
) -> Result<()> {
    refuse_held_back(app_ids)?;

    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::io::BufWriter::new(std::fs::File::create(to)?);
    let mut total = steamgauge_core::claimset::PoolReport::default();
    for &app_id in app_ids {
        let report = steamgauge_core::claimset::export_pool(
            out,
            app_id,
            &reference.join(app_id.to_string()),
            reviews,
            english,
            seed,
            &mut file,
        )?;
        println!(
            "{:<10} {:>5} reviews {:>6} claims  {:>4} reviews already labelled",
            app_id,
            thousands(report.reviews as u64),
            thousands(report.claims as u64),
            thousands(report.labelled as u64)
        );
        total.reviews += report.reviews;
        total.claims += report.claims;
    }
    std::io::Write::flush(&mut file)?;
    println!(
        "\n{} reviews {} claims -> {}",
        thousands(total.reviews as u64),
        thousands(total.claims as u64),
        to.display()
    );
    Ok(())
}

fn run_rare_claims_by_keyword(
    app_ids: &[u32],
    out: &Path,
    claims: usize,
    batch_size: usize,
    seed: u64,
    reference: &Path,
    only: &[String],
) -> Result<()> {
    refuse_held_back(app_ids)?;
    if let Some(unknown) = only.iter().find(|name| {
        !steamgauge_core::rare_subjects::KEYWORDS
            .iter()
            .any(|keywords| keywords.subject == name.as_str())
    }) {
        anyhow::bail!(
            "{unknown} has no keyword list; the subjects that have one are {}",
            steamgauge_core::rare_subjects::KEYWORDS
                .iter()
                .map(|keywords| keywords.subject)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let (mut reviews, mut asked, mut batches) = (0, 0, 0);
    let mut by_subject: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for &app_id in app_ids {
        let dir = reference.join(app_id.to_string());
        let draw =
            steamgauge_core::claimset::draw_by_keyword(out, app_id, &dir, claims, seed, only)?;
        for (subject, count) in &draw.by_subject {
            *by_subject.entry(subject).or_default() += count;
        }
        if draw.drawn.is_empty() {
            println!("{app_id:<10} no keyword matched anything that is not already labelled");
            continue;
        }
        let report =
            steamgauge_core::claimset::write_set(&dir.join("keyword"), &draw.drawn, batch_size)?;
        println!(
            "{:<10} {:>4} reviews {:>5} claims {:>3} batches",
            app_id,
            thousands(report.reviews as u64),
            thousands(report.claims as u64),
            thousands(report.batches as u64)
        );
        reviews += report.reviews;
        asked += report.claims;
        batches += report.batches;
    }

    if asked == 0 {
        anyhow::bail!("no keyword matched a claim; read these games with a current reader first");
    }
    println!(
        "\ndrawn      {:>4} reviews {:>5} claims {:>3} batches",
        thousands(reviews as u64),
        thousands(asked as u64),
        thousands(batches as u64)
    );
    println!(
        "\nwhat each subject's keywords matched, before the labeller has said whether any of it \
         is right:"
    );
    for (subject, count) in &by_subject {
        println!("  {subject:<16} {:>5}", thousands(*count as u64));
    }
    println!(
        "\nA keyword says where a subject tends to be written about and never what it means, so\n\
         a drawn claim is a candidate and the labeller decides. Ingest each with `steamgauge\n\
         ingest-claims <app id> --from <dir> --by <model> --to {}/<app id>/keyword`.\n\
         Every row lands as subset `keyword`, which trains the model and measures nothing: a set\n\
         selected for holding the word \"headset\" cannot say what share of a corpus is about one.",
        reference.display()
    );
    Ok(())
}

/// The size of reader asked for, or else the largest this machine's card has room for, said
/// out loud: a different size gives different answers, and a reading should never be done
/// with one somebody did not know they were getting.
fn reader_size(asked: Option<&str>) -> Result<&'static steamgauge_core::reader::Size> {
    use steamgauge_core::reader::{SIZES, Size, fits};

    if let Some(name) = asked {
        return Size::named(name).ok_or_else(|| {
            let known: Vec<&str> = SIZES.iter().map(|size| size.name).collect();
            anyhow::anyhow!("no reader size `{name}`; there is {}", known.join(" and "))
        });
    }
    let card = steamgauge_core::card::largest();
    let size = fits(card, steamgauge_core::model::REACHES_A_CARD);
    let why = reader_reason(card, steamgauge_core::model::REACHES_A_CARD);
    eprintln!(
        "reader       {} ({why}; --reader chooses another)",
        size.name
    );
    Ok(size)
}

/// What the choice of a reader size rests on: the processor where this build reaches no card,
/// else the card there is.
fn reader_reason(card: Option<steamgauge_core::card::Card>, reaches_a_card: bool) -> String {
    match card {
        _ if !reaches_a_card => "this build reads on the processor".to_owned(),
        Some(card) => format!(
            "a {} GB card{}",
            thousands(card.bytes / 1_000_000_000),
            if card.shared {
                ", shared with the processor"
            } else {
                ""
            }
        ),
        None => "no card reported".to_owned(),
    }
}

/// Fetches the published reader where none is here.
///
/// A reader in any folder but the size's own in the app's model folder is left alone whatever
/// the pins say, because that is how a freshly trained model is tried before it is published.
/// The app's own copy follows the pins.
async fn fetch_reader(size: &steamgauge_core::reader::Size, model_dir: &Path) -> Result<()> {
    if size.here(model_dir) {
        return Ok(());
    }
    if !size.published.is_pinned() {
        anyhow::bail!(
            "no {} claim reader at {} and none has been published yet; train one with \
             training/train.py and export it there, or pass --model",
            size.name,
            model_dir.display()
        );
    }
    eprintln!(
        "fetching the {} claim reader from {}",
        size.name, size.published.repository
    );
    // One line every ten megabytes rather than one per chunk, which would be thousands.
    let mut shown = (String::new(), 0_u64);
    steamgauge_core::reader::ensure(size, model_dir, |progress| {
        if worth_saying(&mut shown, progress.file, progress.downloaded) {
            eprintln!(
                "{}",
                reader_progress_line(progress.file, progress.downloaded, progress.total)
            );
        }
    })
    .await?;
    Ok(())
}

/// Whether a download that has reached `downloaded` bytes of `file` is worth a line: the first
/// of each file, then one per ten megabytes. `shown` holds the file and step last said.
fn worth_saying(shown: &mut (String, u64), file: &str, downloaded: u64) -> bool {
    let step = downloaded / 10_000_000;
    if (file, step) == (shown.0.as_str(), shown.1) {
        return false;
    }
    *shown = (file.to_owned(), step);
    true
}

/// One line of a reader download: the file, and its megabytes so far out of all of them where
/// the total is known.
fn reader_progress_line(file: &str, downloaded: u64, total: Option<u64>) -> String {
    let mb = |bytes: u64| thousands((bytes + 500_000) / 1_000_000);
    match total {
        Some(total) => format!("  {file:<14} {:>6} / {} MB", mb(downloaded), mb(total)),
        None => format!("  {file:<14} {:>6} MB", mb(downloaded)),
    }
}

/// The reader a read uses, fetched where it is not here yet, with the store asked about each
/// game what the reader needs told.
async fn ready_to_read(
    reader: Option<&str>,
    model: Option<PathBuf>,
    app_ids: &[u32],
    out: &Path,
) -> Result<PathBuf> {
    let size = reader_size(reader)?;
    let model_dir = model.unwrap_or_else(|| size.home());
    fetch_reader(size, &model_dir).await?;
    ask_the_store_where_unknown(app_ids, out).await?;
    Ok(model_dir)
}

fn run_read(
    app_ids: &[u32],
    model_dir: &Path,
    options: &steamgauge_core::read::ReadOptions,
) -> Result<()> {
    // Loaded once for the whole slate. Building the session takes longer than reading a
    // small corpus, so doing it per game would be most of the time for a list of them.
    let mut model = steamgauge_core::reader::ClaimReader::load(model_dir)?;
    eprintln!("model        {} on {}", model_dir.display(), model.device());
    if !model.provenance().run_id.is_empty() {
        eprintln!("run          {}", model.provenance().run_id);
    }
    eprintln!("threshold    {:.2}", model.provenance().threshold);
    if options.depth != steamgauge_core::read::Depth::Deep {
        eprintln!(
            "depth        {}: each review is one point, which understates anyone who wrote \
             more than a sentence",
            options.depth.as_str()
        );
    }
    for &app_id in app_ids {
        read_one(&mut model, app_id, options)?;
    }
    Ok(())
}

/// What the model was asked, and what the read answered without it: a claim written before
/// in the corpus, or one the last reading answered for a review unchanged since.
fn print_asked(report: &steamgauge_core::read::ReadReport) {
    if let Some(line) = asked_line(report.forward_passes, report.kept, report.claims) {
        println!("{line}");
    }
    if let Some(line) = kept_line(report.kept) {
        println!("{line}");
    }
}

/// How many claims the model was asked, and what share of the corpus it was spared.
fn asked_line(forward_passes: u64, kept: u64, claims: u64) -> Option<String> {
    (forward_passes > 0 && claims > 0).then(|| {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a corpus is millions of claims, not 2^53 of them"
        )]
        let repeated = 1.0 - (forward_passes + kept) as f64 / claims as f64;
        format!(
            "asked        {} of them ({} of the corpus was written before)",
            thousands(forward_passes),
            percent(repeated)
        )
    })
}

/// How many answers the last reading supplied, said only where it supplied some.
fn kept_line(kept: u64) -> Option<String> {
    (kept > 0).then(|| {
        format!(
            "kept         {} answers from the last reading, their reviews unchanged",
            thousands(kept)
        )
    })
}

/// The claim count a read has just passed an announcement at, one per 25,000 distinct claims,
/// when that is past the last `announced`.
fn announcement(claims_read: u64, announced: u64) -> Option<u64> {
    let step = claims_read / 25_000;
    (step > announced).then_some(step)
}

/// The time a read took, with its rate in claims asked a second where there is one.
fn took_line(took: Duration, forward_passes: u64) -> String {
    match forward_passes.checked_div(took.as_secs()) {
        Some(rate) if rate > 0 => format!(
            "took         {} ({} claims a second)",
            elapsed(took),
            thousands(rate)
        ),
        _ => format!("took         {}", elapsed(took)),
    }
}

/// The subjects a reading found mentioned at all, the most mentioned first.
fn mentioned(
    subjects: &[steamgauge_core::read::SubjectCount],
) -> Vec<&steamgauge_core::read::SubjectCount> {
    let mut ranked: Vec<_> = subjects
        .iter()
        .filter(|subject| subject.mention_reviews > 0)
        .collect();
    ranked.sort_by_key(|subject| std::cmp::Reverse(subject.mention_reviews));
    ranked
}

/// The reviews the splitter found no claim in, said only where there were some.
fn claimless_line(claimless: u64) -> Option<String> {
    (claimless > 0).then(|| {
        format!(
            "no claim     {} reviews the splitter found no point in at all",
            thousands(claimless)
        )
    })
}

fn read_one(
    model: &mut steamgauge_core::reader::ClaimReader,
    app_id: u32,
    options: &steamgauge_core::read::ReadOptions,
) -> Result<()> {
    steamgauge_core::embed::latest_snapshot(&options.out_dir, app_id)?;
    eprintln!("reading app {app_id}");

    // Printed whether or not anyone is watching a terminal: this is the pass that takes
    // hours, and a log with nothing in it is indistinguishable from a hang.
    let mut announced = 0;
    let report = steamgauge_core::read::read_corpus(model, app_id, options, |progress| {
        let Some(step) = announcement(progress.claims_read, announced) else {
            return;
        };
        announced = step;
        eprintln!(
            "  {} distinct claims read, {} reviews counted",
            thousands(progress.claims_read),
            thousands(progress.reviews_counted),
        );
    })?;
    let path =
        steamgauge_core::embed::latest_snapshot(&options.out_dir, app_id)?.join("reading.json");
    report.save(&path)?;

    println!("app          {}", report.app_id);
    if let Some(language) = &report.language {
        println!(
            "counted      {} {language} reviews of {} in the corpus",
            thousands(report.reviews),
            thousands(report.corpus_reviews)
        );
    } else {
        println!("counted      {} reviews", thousands(report.reviews));
    }
    println!("claims       {}", thousands(report.claims));
    print_asked(&report);
    if let Some(share) = report.unclassified_share() {
        println!(
            "no subject   {} claims ({}), and {} reviews that name nothing at all",
            thousands(report.unclassified_claims),
            percent(share),
            thousands(report.silent_reviews)
        );
    }
    if let Some(line) = claimless_line(report.claimless_reviews) {
        println!("{line}");
    }
    if let Some(ratio) = report.declined_against_usual()
        && report.declined_unusually()
    {
        println!(
            "             {ratio:.1}x what this model declines on a game it has not seen. This \
             corpus is\n             about something the taxonomy has no row for; `steamgauge \
             distinct` will find it."
        );
    }
    // Beside the time, because a reading is the one thing here that takes hours and the only
    // way to tell a slow machine from a slow build is a rate.
    println!("{}", took_line(report.elapsed, report.forward_passes));
    println!("written to   {}\n", path.display());

    println!(
        "{:<26} {:>9} {:>8} {:>8} {:>9} {:>8}",
        "subject", "reviews", "rate", "praise", "complaint", "mixed"
    );
    for subject in mentioned(&report.subjects) {
        println!(
            "{:<26} {:>9} {:>8} {:>8} {:>9} {:>8}",
            subject.label,
            thousands(subject.mention_reviews),
            part_of(subject.mention_reviews, report.reviews),
            thousands(subject.praised),
            thousands(subject.criticised),
            thousands(subject.mixed),
        );
    }
    print_differences(&report);
    Ok(())
}

/// Where one kind of reviewer says something more or less often than everyone else, by more
/// than chance: what the report lists under "Who said it".
fn print_differences(report: &steamgauge_core::read::ReadReport) {
    let found = steamgauge_core::who::findings(report);
    println!("\nwhere reviewers differ");
    if found.is_empty() {
        println!("  nowhere by more than chance");
    }
    for finding in found {
        println!("  {}", finding.sentence);
    }
}

fn run_recount(app_ids: &[u32], out: &Path, model_dir: &Path, top_helpful: usize) -> Result<()> {
    let provenance = steamgauge_core::reader::Provenance::load(model_dir)?;
    eprintln!("reader       {}", model_dir.display());
    if !provenance.run_id.is_empty() {
        eprintln!("run          {}", provenance.run_id);
    }
    for &app_id in app_ids {
        let snapshot = steamgauge_core::embed::latest_snapshot(out, app_id)?;
        eprintln!("recounting app {app_id}");
        let report = steamgauge_core::read::recount_corpus(
            out,
            app_id,
            top_helpful,
            &provenance,
            &std::sync::atomic::AtomicBool::new(false),
            |progress| {
                eprintln!("  {} reviews counted", thousands(progress.reviews_counted));
            },
        )?;
        let path = snapshot.join("reading.json");
        report.save(&path)?;
        println!(
            "app          {}\ncounted      {} reviews, {} claims, in {}\nwritten to   {}",
            report.app_id,
            thousands(report.reviews),
            thousands(report.claims),
            elapsed(report.elapsed),
            path.display()
        );
        print_differences(&report);
        println!();
    }
    Ok(())
}

/// Every game under a reference root whose named set has been labelled, in order: the random
/// draw where `set` is `None`.
fn labelled_with(reference: &Path, set: Option<&str>) -> Result<Vec<u32>> {
    Ok(steamgauge_core::claimset::labelled_games(reference)?
        .into_iter()
        .filter(|app_id| {
            let mut dir = reference.join(app_id.to_string());
            if let Some(set) = set {
                dir.push(set);
            }
            dir.join("labels.json").is_file()
        })
        .collect())
}

/// What a revisit asks about: the claims that use these words or sit under these subjects, in
/// these games or in every game where none is named.
fn revisit_question(
    words: &[String],
    subjects: &[String],
    app_ids: &[u32],
) -> steamgauge_core::claimset::Question {
    steamgauge_core::claimset::Question {
        words: words.to_vec(),
        subjects: subjects.to_vec(),
        apps: app_ids.to_vec(),
        ..steamgauge_core::claimset::Question::default()
    }
}

/// The sets a draw cleared because it no longer asks about them, said only where there were some.
fn cleared_line(cleared: usize) -> Option<String> {
    (cleared > 0).then(|| {
        format!(
            "cleared    {} sets this draw no longer asks about",
            thousands(cleared as u64)
        )
    })
}

/// Draws the claims a revision puts back in question, one set per game.
fn run_revisit(
    words: &[String],
    subjects: &[String],
    app_ids: &[u32],
    reference: &Path,
    batch_size: usize,
) -> Result<()> {
    let question = revisit_question(words, subjects, app_ids);
    let drawn = steamgauge_core::claimset::draw_revisits(reference, &[question], batch_size)?;
    if drawn.sets.is_empty() {
        anyhow::bail!("no labelled claim uses any of those words; nothing to revisit");
    }
    let (mut reviews, mut claims, mut games) = (0, 0, std::collections::BTreeSet::new());
    for set in &drawn.sets {
        let named = if set.set.is_empty() {
            set.app_id.to_string()
        } else {
            format!("{}/{}", set.app_id, set.set)
        };
        println!(
            "{:<20} {:>4} reviews {:>5} claims {:>3} batches",
            named,
            thousands(set.report.reviews as u64),
            thousands(set.report.claims as u64),
            thousands(set.report.batches as u64)
        );
        reviews += set.report.reviews;
        claims += set.report.claims;
        games.insert(set.app_id);
    }

    println!(
        "\ndrawn      {:>4} reviews {:>5} claims over {} games",
        thousands(reviews as u64),
        thousands(claims as u64),
        thousands(games.len() as u64)
    );
    if let Some(line) = cleared_line(drawn.cleared) {
        println!("{line}");
    }
    println!(
        "\nHand these to a labeller with the current sheet, exactly as a fresh set. Ingest\n\
         each with `steamgauge ingest-revisit <app id> --from <dir>`, which replaces only the\n\
         claims asked about and leaves every other label where it was. A set printed as\n\
         `<app id>/<set>` ingests with `--to reference/claims/<app id>/<set>`, or its answers\n\
         land on the random draw's labels and place nothing."
    );
    Ok(())
}

/// Where a served page writes its answers unless told. The page writes the whole file on every
/// answer, so judgements of what else is acceptable get a file of their own and never replace
/// a file of gold answers.
fn answers_file(acceptable: bool, person: &str) -> PathBuf {
    let kind = if acceptable { "acceptable" } else { "answers" };
    PathBuf::from(format!("gold-{kind}-{person}.json"))
}

fn a_person(written: &str) -> std::result::Result<String, String> {
    steamgauge_core::gold::person(written)
        .map(ToOwned::to_owned)
        .map_err(|error| error.to_string())
}

/// How the adjudication page reaches the person answering it.
///
/// An enum rather than a flag beside the paths, because the two are exclusive: a served page
/// writes its answers as they are made and has nowhere to put an HTML file, and a written one
/// has no port.
enum Delivery<'a> {
    Written(&'a Path),
    Served { answers: PathBuf, port: u16 },
}

/// Who is asked, and what: how many of each kind of claim, in which languages, against which
/// second reading.
struct Asking<'a> {
    person: &'a str,
    blind: usize,
    splits: steamgauge_core::gold::Splits,
    seed: u64,
    languages: &'a [String],
    reading: &'a str,
    rejudge: bool,
    acceptable: bool,
    boundaries: &'a [(String, String)],
}

/// A share of the card's time, refusing what is none: at zero a read would rest forever.
fn card_share(written: &str) -> std::result::Result<f64, String> {
    let share: f64 = written
        .parse()
        .map_err(|error| format!("{written} is not a number ({error})"))?;
    if share > 0.0 && share <= 1.0 {
        Ok(share)
    } else {
        Err(format!(
            "{written} is not a share of the card's time, above 0 and at most 1"
        ))
    }
}

/// Reads `difficulty/gameplay` as the two subjects it names, refusing a subject the sheet
/// does not have: a typo would otherwise draw an empty page and look like agreement.
fn a_boundary(written: &str) -> std::result::Result<(String, String), String> {
    let (left, right) = written
        .split_once('/')
        .ok_or_else(|| format!("{written} is not two subjects separated by a slash"))?;
    for side in [left, right] {
        if steamgauge_core::taxonomy::by_id(side).is_none() {
            return Err(format!(
                "{side} is not a subject on the sheet; `steamgauge brief` lists them"
            ));
        }
    }
    if left == right {
        return Err(format!("{left} is not a boundary with itself"));
    }
    Ok((left.to_owned(), right.to_owned()))
}

fn run_gold(
    reference: &Path,
    out: &Path,
    asking: &Asking<'_>,
    delivery: Delivery<'_>,
) -> Result<()> {
    let Asking {
        person,
        blind,
        splits,
        seed,
        languages,
        reading,
        rejudge,
        acceptable,
        boundaries,
    } = *asking;
    if acceptable {
        let (questions, found) = steamgauge_core::gold::offered(reference, out, person)?;
        if questions.is_empty() {
            anyhow::bail!(
                "the library's reader agrees with every answer {person} gave under {}, or every \
                 other subject it gave has been judged already; nothing to ask",
                reference.display()
            );
        }
        println!(
            "acceptable {} gold answers the reader gave another subject for, over {} games, \
             asked whether that subject would also do; {} it answered the same are not asked",
            thousands(found.split as u64),
            thousands(found.games as u64),
            thousands(found.agreed as u64)
        );
        print_recut(&mut std::io::stdout(), found.recut)?;
        return deliver(
            steamgauge_core::gold::render(&questions, &found, person),
            delivery,
        );
    }
    if rejudge {
        let (questions, found) = steamgauge_core::gold::rejudge(reference, reading, person)?;
        if questions.is_empty() {
            anyhow::bail!(
                "no answer {person} gave under {} differs from the first labeller's; nothing to \
                 judge again",
                reference.display()
            );
        }
        println!(
            "rejudge    {} gold answers differ from the first labeller's, shown with both \
             labellers' answers, the person's own and the sheet's rule for each; {} agree \
             and are not asked",
            thousands(found.split as u64),
            thousands(found.agreed as u64)
        );
        print_recut(&mut std::io::stdout(), found.recut)?;
        return deliver(
            steamgauge_core::gold::render(&questions, &found, person),
            delivery,
        );
    }
    let (questions, found) = steamgauge_core::gold::draw(
        reference,
        &steamgauge_core::gold::Asked {
            blind,
            splits,
            seed,
            languages,
            reading,
            boundaries,
        },
    )?;
    if questions.is_empty() {
        anyhow::bail!(
            "no held-out game under {} has both a drawn sample and labels; nothing to adjudicate",
            reference.display()
        );
    }
    let page = steamgauge_core::gold::render(&questions, &found, person);

    say_what_was_drawn(&mut std::io::stdout(), &found, reading)?;

    deliver(page, delivery)
}

/// What a draw turned out to be, in the order a person reads it: what they are being asked,
/// then what was held back from them and why.
fn say_what_was_drawn(
    out: &mut impl std::io::Write,
    found: &steamgauge_core::gold::GoldDraw,
    reading: &str,
) -> std::io::Result<()> {
    let languages = &found.languages;
    let boundaries = &found.boundaries;
    writeln!(out, "games      {} held out", thousands(found.games as u64))?;
    if !languages.is_empty() {
        writeln!(
            out,
            "languages  {} only, so every figure from this is about {} rather than the corpus",
            languages.join(" and "),
            languages.join(" and ")
        )?;
    }
    writeln!(
        out,
        "blind      {} claims, no answer shown",
        thousands(found.blind as u64)
    )?;
    writeln!(
        out,
        "settled    {} of them are claims both labellers already answered the same way, drawn \
         in their own proportion and scored apart afterwards",
        thousands(found.settled as u64)
    )?;
    writeln!(
        out,
        "split      {} claims the `{reading}` reading answered differently, asked first",
        thousands(found.split as u64)
    )?;
    if !boundaries.is_empty() {
        writeln!(
            out,
            "aimed at   {}, leaving {} disagreements on other boundaries unasked",
            boundaries
                .iter()
                .map(|(left, right)| format!("{left}/{right}"))
                .collect::<Vec<_>>()
                .join(", "),
            thousands(found.elsewhere as u64)
        )?;
    }
    writeln!(
        out,
        "contested  {} of those had neither labeller hedging, which is where an hour buys most",
        thousands(found.contested_sure as u64)
    )?;
    writeln!(
        out,
        "agreed     {} claims both labellers already answered the same way",
        thousands(found.agreed as u64)
    )?;
    if found.declined > 0 {
        writeln!(
            out,
            "held back  {} template options the reviewer left blank, which no adjudicator can \
             answer and which the current splitter would never have cut",
            thousands(found.declined as u64)
        )?;
    }
    print_recut(out, found.recut)?;
    print_other_words(out, found.other_words)?;
    if found.mistagged > 0 {
        writeln!(
            out,
            "mistagged  {} claims are written in a script their Steam language tag does not \
             use, which the language filter reads and a person cannot",
            thousands(found.mistagged as u64)
        )?;
    }
    Ok(())
}

fn print_recut(out: &mut impl std::io::Write, recut: usize) -> std::io::Result<()> {
    if recut > 0 {
        writeln!(
            out,
            "recut      {} labels name bytes this build cuts no claim at, so what they \
             were written about is not something anybody would be handed now",
            thousands(recut as u64)
        )?;
    }
    Ok(())
}

fn print_other_words(out: &mut impl std::io::Write, other_words: usize) -> std::io::Result<()> {
    if other_words > 0 {
        writeln!(
            out,
            "{} rows held back because the kept review does not hold their words at the bytes \
             the label names: the review was edited after its draw, or the set was drawn again \
             under another cut",
            thousands(other_words as u64)
        )?;
    }
    Ok(())
}

/// Writes the page, or serves it and writes every answer as it is made.
fn deliver(page: String, delivery: Delivery<'_>) -> Result<()> {
    match delivery {
        Delivery::Written(to) => {
            std::fs::write(to, page)?;
            println!("page       {}", to.display());
            println!(
                "\nOpen it, answer, export, then `steamgauge ingest-gold --from <the file>`.\n\
                 The page holds review text: it fetches nothing, sends nothing, and is never \
                 committed.\n`--serve` writes every answer to disk as it is made instead, \
                 which is one fewer thing to remember."
            );
        }
        Delivery::Served { answers, port } => {
            if let Some(line) = answers_held_line(steamgauge_core::serve::answers_held(&answers)) {
                println!("{line}");
            }
            println!(
                "\nNothing leaves this machine: the page is served on the loopback address and \
                 the only thing written is the answers file."
            );
            steamgauge_core::serve::Adjudication::new(page, answers)
                .serve(port, &|said| println!("{said}"))?;
        }
    }
    Ok(())
}

/// What a served page says of the answers it picks up from, or nothing for a first sitting.
fn answers_held_line(already: usize) -> Option<String> {
    (already > 0).then(|| {
        format!(
            "answers    {} already on disk, and the page picks up where they end",
            thousands(already as u64)
        )
    })
}

/// Refuses gold answers given against different wording from this build's.
///
/// A gold label is the only thing in this project that cannot be recomputed, so it is the only
/// one that must never be filed against a sheet it did not answer. An answer given under moved
/// boundaries is not a worse label. It is a label to a different question, and nothing
/// downstream could ever tell the two apart again.
fn answered_this_sheet<'a>(
    out: &mut impl std::io::Write,
    stamps: impl Iterator<Item = Option<&'a str>>,
) -> Result<()> {
    let sheet = steamgauge_core::taxonomy::sheet();
    let (mut stale, mut unstamped, mut was) = (0_usize, 0_usize, String::new());
    for stamp in stamps {
        match stamp {
            None => unstamped += 1,
            Some(other) if other != sheet => {
                stale += 1;
                other.clone_into(&mut was);
            }
            Some(_) => {}
        }
    }
    if stale > 0 {
        anyhow::bail!(
            "{} of these answers were given against sheet `{was}` and this build's is \
             `{sheet}`. They answer different wording, so merging them would file one as the \
             other. Draw the page again and re-ask them.",
            thousands(stale as u64)
        );
    }
    if unstamped > 0 {
        writeln!(
            out,
            "unstamped  {} answers predate the page recording which sheet they \
             answered, so nothing can check them against this one",
            thousands(unstamped as u64)
        )?;
    }
    Ok(())
}

/// Where an answer sits: the game, the review and the claim's place in it.
type AnswerKey = (u32, String, u16);

/// One claim as a person answered it on the gold page.
#[derive(serde::Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one key the page records on its own; no two of them name one state"
)]
struct Adjudicated {
    app_id: u32,
    review_id: String,
    index: u16,
    /// Either may be missing: the page writes the file as keys are pressed, so a claim given
    /// a subject and not yet a polarity is in it, half answered.
    #[serde(default)]
    subject: String,
    #[serde(default)]
    polarity: String,
    #[serde(default)]
    ambiguous: bool,
    #[serde(default)]
    split_wrong: bool,
    #[serde(default)]
    unsure: bool,
    /// Given with the labellers' answers and the sheet's rule in view, after a first answer
    /// given cold. How many of these there are is the finding a re-judge pass is run for.
    #[serde(default)]
    rejudged: bool,
    /// Which sheet the person was reading when they answered. Absent on anything exported
    /// before the page recorded it.
    #[serde(default)]
    sheet: Option<String>,
    /// On an acceptability question: the reader's subject the person was asked about, and
    /// whether they would accept it. Such a row is a judgement beside a gold answer, not one.
    #[serde(default)]
    offered: Option<String>,
    #[serde(default)]
    acceptable: Option<bool>,
    /// Who gave it, as the page was made out to them.
    by: String,
}

impl Adjudicated {
    fn key(&self) -> AnswerKey {
        (self.app_id, self.review_id.clone(), self.index)
    }
}

/// Rewrites the answers file without the answers named, keeping every field the page wrote
/// on the rest.
///
/// Beside the file and then renamed over it, the way the server writes it, so a crash
/// mid-write cannot leave half an adjudication where the whole one was. Rows are matched by
/// claim, which is how the page and the server address them too.
fn drop_answers(from: &Path, useless: &[AnswerKey]) -> Result<()> {
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(from)?)?;
    let gone: std::collections::HashSet<&AnswerKey> = useless.iter().collect();
    let kept: Vec<serde_json::Value> = rows
        .into_iter()
        .filter(|row| {
            let key = (
                row.get("app_id").and_then(serde_json::Value::as_u64),
                row.get("review_id").and_then(serde_json::Value::as_str),
                row.get("index").and_then(serde_json::Value::as_u64),
            );
            let (Some(app_id), Some(review_id), Some(index)) = key else {
                return true;
            };
            let (Ok(app_id), Ok(index)) = (u32::try_from(app_id), u16::try_from(index)) else {
                return true;
            };
            !gone.contains(&(app_id, review_id.to_owned(), index))
        })
        .collect();
    steamgauge_core::whole_file::write(from, &serde_json::to_vec_pretty(&kept)?)?;
    Ok(())
}

/// Turns one game's answers into its gold set, and says what it would not take.
///
/// Returns how many claims it wrote and how many of them the labeller already on record had
/// answered the same way. What it would not take is added to `useless`: an answer on a blank
/// template option, on a claim the set does not have, or on a span this build cuts no claim
/// at, none of which any future build will score, so none of which the file need keep.
fn adjudicate_one_game(
    app_id: u32,
    dir: &Path,
    rows: &[&Adjudicated],
    cut: &steamgauge_core::claimset::CutSpans,
    by: &str,
    useless: &mut Vec<AnswerKey>,
) -> Result<(usize, usize)> {
    let existing: Vec<steamgauge_core::claimset::ClaimLabel> =
        serde_json::from_slice(&std::fs::read(dir.join("labels.json"))?)?;
    let silver: std::collections::HashMap<(&str, u16), &steamgauge_core::claimset::ClaimLabel> =
        existing
            .iter()
            .map(|label| ((label.review_id.as_str(), label.index), label))
            .collect();

    // Where the claim's own words are. The draw holds blank template options back, but an
    // answers file can be older than that rule or hand-written, and a gold label on an option
    // its author declined is worse than a missing one: it is scored as truth.
    let drawn: Vec<steamgauge_core::claimset::DrawnReview> =
        serde_json::from_slice(&std::fs::read(dir.join("sample.json"))?)?;
    let said: std::collections::HashMap<(&str, u16), &str> = drawn
        .iter()
        .flat_map(|review| {
            review
                .claims
                .iter()
                .map(move |claim| ((review.id.as_str(), claim.index), claim.text.as_str()))
        })
        .collect();

    let mut gold: Vec<steamgauge_core::claimset::ClaimLabel> = Vec::new();
    let mut agreed = 0;
    let mut unplaced = 0_u64;
    let mut declined = 0_u64;
    let mut recut = 0_u64;
    for answer in rows {
        if said
            .get(&(answer.review_id.as_str(), answer.index))
            .is_some_and(|text| steamgauge_core::claims::is_not_a_claim(text))
        {
            declined += 1;
            useless.push(answer.key());
            continue;
        }
        // The span comes through from the claim the person was actually shown. A label that
        // carries only an index names whatever sentence sits there after the next splitter
        // change, which is the mistake this project already made once.
        let Some(was) = silver.get(&(answer.review_id.as_str(), answer.index)) else {
            unplaced += 1;
            useless.push(answer.key());
            continue;
        };
        // An answers file can be older than the rule the draw now applies, and a gold label on
        // a span this build no longer cuts is scored as truth about a claim that is not there.
        if !steamgauge_core::gold::still_cut(cut, was) {
            recut += 1;
            useless.push(answer.key());
            continue;
        }
        agreed += usize::from(was.subject == answer.subject);
        gold.push(steamgauge_core::claimset::ClaimLabel {
            review_id: answer.review_id.clone(),
            index: answer.index,
            app_id: answer.app_id,
            language: was.language.clone(),
            subset: was.subset.clone(),
            start: was.start,
            end: was.end,
            taxonomy: steamgauge_core::taxonomy::sheet(),
            produced_by: by.to_owned(),
            subject: answer.subject.clone(),
            polarity: answer.polarity.clone(),
            // The page does not ask about irony: the brief already says polarity is what the
            // reviewer meant, so an adjudicator's polarity has accounted for it.
            ironic: false,
            confidence: if answer.unsure { "low" } else { "high" }.to_owned(),
            ambiguous: answer.ambiguous,
            split_wrong: answer.split_wrong,
            // The page asks for the one subject a claim is chiefly about, so the gold set scores
            // that and says nothing about any other.
            also: None,
        });
    }
    say_refused(&mut std::io::stdout(), app_id, [unplaced, declined, recut])?;

    let given = gold.len();
    let held = file_gold(dir, by, gold)?;
    println!(
        "{app_id:>9}  {} adjudicated, {} held for {by}",
        thousands(given as u64),
        thousands(held as u64)
    );
    Ok((given, agreed))
}

/// What an adjudication would not take from one game, a line for each kind there was.
fn say_refused(
    out: &mut impl std::io::Write,
    app_id: u32,
    [unplaced, declined, recut]: [u64; 3],
) -> std::io::Result<()> {
    if unplaced > 0 {
        writeln!(
            out,
            "{app_id:>9}  {} answers name a claim this set does not have",
            thousands(unplaced)
        )?;
    }
    if declined > 0 {
        writeln!(
            out,
            "{app_id:>9}  {} answers are on a template option its author left blank, \
             refused",
            thousands(declined)
        )?;
    }
    if recut > 0 {
        writeln!(
            out,
            "{app_id:>9}  {} answers name a span this build does not cut a claim at, refused",
            thousands(recut)
        )?;
    }
    Ok(())
}

/// The labels in a file, none if there is no file yet, and an error for any other trouble reading
/// it, so that a file that is there but unreadable is never filed over as if it were empty.
fn labels_on_file(path: &Path) -> Result<Vec<steamgauge_core::claimset::ClaimLabel>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// Files `given` with what `by` answered before, by claim, and returns how many they hold.
///
/// Merged rather than replaced because one person answers several pages over the same games,
/// one per language: a file replacing the whole game would lose every answer from the page
/// before. An answer given again replaces the old one.
fn file_gold(
    dir: &Path,
    by: &str,
    mut given: Vec<steamgauge_core::claimset::ClaimLabel>,
) -> Result<usize> {
    let out = steamgauge_core::gold::answers_of(dir, by);
    let before = labels_on_file(&out.join("labels.json"))?;
    let now: std::collections::HashSet<(String, steamgauge_core::claims::Span)> = given
        .iter()
        .map(|label| {
            let (review, span) = label.bytes_named();
            (review.to_owned(), span)
        })
        .collect();
    given.extend(before.into_iter().filter(|label| {
        let (review, span) = label.bytes_named();
        !now.contains(&(review.to_owned(), span))
    }));
    // The answers file is in the order the page wrote and the server merged, which moves
    // whenever an answer is given again. Filed by claim, the next commit's diff is the answers
    // that changed and nothing else.
    given.sort_by(|a, b| (&a.review_id, a.index).cmp(&(&b.review_id, b.index)));
    std::fs::create_dir_all(&out)?;
    steamgauge_core::whole_file::write(
        &out.join("labels.json"),
        &serde_json::to_vec_pretty(&given)?,
    )?;
    Ok(given.len())
}

fn run_ingest_gold(from: &Path, reference: &Path) -> Result<()> {
    let answers: Vec<Adjudicated> = serde_json::from_slice(&std::fs::read(from)?)?;
    let person = answered_by(&answers)?.to_owned();
    let by = person.as_str();

    let (judged, answers): (Vec<Adjudicated>, Vec<Adjudicated>) = answers
        .into_iter()
        .partition(|answer| answer.offered.is_some());

    // A subject without a polarity is a claim somebody is still on, not a label: the page
    // keeps it so they can finish it, and a gold label with half its answer would be scored
    // as truth about the half nobody gave.
    let (answers, unfinished): (Vec<Adjudicated>, Vec<Adjudicated>) = answers
        .into_iter()
        .partition(|answer| !answer.subject.is_empty() && !answer.polarity.is_empty());
    if !unfinished.is_empty() {
        println!(
            "unfinished {} answers have a subject or a polarity but not both; the page still \
             asks them",
            thousands(unfinished.len() as u64)
        );
    }

    // Every row is checked before the first is filed, so a file drawn under another sheet
    // leaves the reference set as it was.
    answered_this_sheet(
        &mut std::io::stdout(),
        judged
            .iter()
            .chain(&answers)
            .map(|answer| answer.sheet.as_deref()),
    )?;
    if !judged.is_empty() {
        keep_judged(&judged, reference, by)?;
        if answers.is_empty() {
            return Ok(());
        }
    }
    let mut by_game: std::collections::BTreeMap<u32, Vec<&Adjudicated>> =
        std::collections::BTreeMap::new();
    for answer in &answers {
        by_game.entry(answer.app_id).or_default().push(answer);
    }

    let mut written = 0;
    let mut agreed = 0;
    let mut useless: Vec<AnswerKey> = Vec::new();
    for (app_id, rows) in by_game {
        let dir = reference.join(app_id.to_string());
        let answered: std::collections::HashSet<String> =
            rows.iter().map(|answer| answer.review_id.clone()).collect();
        // An answer on a span this build no longer cuts would be scored as truth about a claim
        // no reader is handed, and only the review's kept text says which spans it cuts.
        let cut = steamgauge_core::claimset::spans_cut_in(&dir, &answered)?;
        let (wrote, matched) = adjudicate_one_game(app_id, &dir, &rows, &cut, by, &mut useless)?;
        written += wrote;
        agreed += matched;
    }
    if !useless.is_empty() {
        drop_answers(from, &useless)?;
        println!(
            "removed    {} answers nothing will ever score, from {}: on a blank template \
             option, on a claim the set does not have, or on a span this build cuts no claim at",
            thousands(useless.len() as u64),
            from.display()
        );
    }

    println!("\ngold       {} claims by {by}", thousands(written as u64));
    let rejudged = answers.iter().filter(|answer| answer.rejudged).count();
    if rejudged > 0 {
        println!(
            "rejudged   {} of them were answered again with the labellers' answers and \
             the sheet's rule in view, and that answer is the one filed",
            thousands(rejudged as u64)
        );
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "an adjudicated set is thousands of claims at most"
    )]
    let share = agreed as f64 / written.max(1) as f64;
    println!(
        "agreement  {} of them ({}) match the labeller already on record",
        thousands(agreed as u64),
        measured_share(Some(share))
    );
    println!(
        "\nThat share is the first honest accuracy figure this project has: everything else is\n\
         a model agreeing with a model."
    );
    Ok(())
}

/// Files each judgement of whether a reader's other subject would also do beside the gold
/// labels of its set and leaves the labels themselves as they are.
/// The one person a file of answers is from. A page is made for one person and stamps every
/// answer with their name, so a file naming two was put together by hand, and filing it under
/// either would put one person's answers in the other's place.
fn answered_by(answers: &[Adjudicated]) -> Result<&str> {
    let people: std::collections::BTreeSet<&str> =
        answers.iter().map(|answer| answer.by.as_str()).collect();
    match people.into_iter().collect::<Vec<_>>().as_slice() {
        [one] => Ok(steamgauge_core::gold::person(one)?),
        [] => anyhow::bail!("the file holds no answers"),
        several => anyhow::bail!(
            "the file holds answers from {}; a page is answered by one person, so ingest each \
             person's file on its own",
            several.join(" and ")
        ),
    }
}

fn keep_judged(judged: &[Adjudicated], reference: &Path, by: &str) -> Result<()> {
    let mut by_game: std::collections::BTreeMap<u32, Vec<steamgauge_core::gold::Acceptable>> =
        std::collections::BTreeMap::new();
    for row in judged {
        let (Some(subject), Some(acceptable)) = (&row.offered, row.acceptable) else {
            continue;
        };
        by_game
            .entry(row.app_id)
            .or_default()
            .push(steamgauge_core::gold::Acceptable {
                review_id: row.review_id.clone(),
                index: row.index,
                subject: subject.clone(),
                acceptable,
                by: by.to_owned(),
            });
    }
    let (mut yes, mut no) = (0, 0);
    for (app_id, rows) in &by_game {
        steamgauge_core::gold::keep_acceptable(&reference.join(app_id.to_string()), by, rows)?;
        yes += rows.iter().filter(|row| row.acceptable).count();
        no += rows.iter().filter(|row| !row.acceptable).count();
    }
    println!(
        "acceptable {} of the reader's other subjects would also do and {} would not, \
         filed beside the gold labels by {by}; the labels are unchanged",
        thousands(yes as u64),
        thousands(no as u64)
    );
    Ok(())
}

fn run_ingest_revisit(app_id: u32, from: &Path, by: &str, to: Option<PathBuf>) -> Result<()> {
    if by.trim().is_empty() {
        anyhow::bail!("--by names the labeller who answered the revisit and cannot be empty");
    }
    let dir = to.unwrap_or_else(|| steamgauge_core::claimset::default_reference_dir(app_id));
    let report = steamgauge_core::claimset::ingest_revisit(&dir, from, by.trim())?;
    println!("app        {app_id}");
    println!("revisited  {} claims", thousands(report.accepted as u64));
    println!(
        "moved      {} of them to another subject",
        thousands(u64::from(report.moved))
    );
    for (what, which) in [("unknown", &report.unknown), ("rejected", &report.rejected)] {
        if !which.is_empty() {
            println!("{what}    {} claims", thousands(which.len() as u64));
            for one in which.iter().take(5) {
                println!("  {one}");
            }
        }
    }
    Ok(())
}

fn run_second_opinion(
    app_ids: &[u32],
    reference: &Path,
    share: f64,
    batch_size: usize,
    seed: u64,
    subset: Option<&str>,
    into: &str,
) -> Result<()> {
    if let Some(subset) = subset
        && !steamgauge_core::claimset::TEACHING_SETS.contains(&subset)
    {
        anyhow::bail!(
            "`{subset}` is not a draw this build knows: {}",
            steamgauge_core::claimset::TEACHING_SETS.join(", ")
        );
    }
    let wanted = if app_ids.is_empty() {
        labelled_with(reference, subset)?
    } else {
        app_ids.to_vec()
    };
    if wanted.is_empty() {
        anyhow::bail!("no labelled sets under {}", reference.display());
    }

    let (mut reviews, mut claims, mut batches) = (0, 0, 0);
    for app_id in wanted {
        let mut dir = reference.join(app_id.to_string());
        if let Some(subset) = subset {
            dir = dir.join(subset);
        }
        let target = dir.join(into);
        let drawn = steamgauge_core::claimset::draw_second(&dir, share, seed)?;
        // A reading grows by drawing again with a larger share: the same seed ranks the set the
        // same way, so the reviews already read are the head of the new draw and only the rest
        // go out. A draw that leaves out a review already read would have the ingest drop its
        // labels, since a label is kept only for a claim the sample asks about.
        let answered = steamgauge_core::claimset::answered_reviews(&target, &drawn)?;
        let already = steamgauge_core::claimset::answered_reviews(
            &target,
            &steamgauge_core::claimset::draw_second(&dir, 1.0, seed)?,
        )?;
        if already.len() > answered.len() {
            anyhow::bail!(
                "{} already holds {} labelled reviews this draw leaves out; draw with the seed \
                 and at least the share it was drawn with, or name another reading with --into",
                target.display(),
                thousands((already.len() - answered.len()) as u64)
            );
        }
        let report = steamgauge_core::claimset::write_set_handing_out(
            &target, &drawn, batch_size, &answered,
        )?;
        reviews += report.reviews;
        claims += report.claims;
        batches += report.batches;
        let kept = if answered.is_empty() {
            String::new()
        } else {
            format!(
                "  ({} reviews already read)",
                thousands(answered.len() as u64)
            )
        };
        println!(
            "{app_id:<9} {:>4} reviews  {:>5} claims  {:>3} batches{kept}",
            thousands(report.reviews as u64),
            thousands(report.claims as u64),
            thousands(report.batches as u64)
        );
    }

    println!(
        "\ndrawn        {} reviews, {} claims, {} batches",
        thousands(reviews as u64),
        thousands(claims as u64),
        thousands(batches as u64)
    );
    println!(
        "\nHand these to a different labeller from the one that did the first pass, and give \
         it\nthe same sheet and nothing else. A second opinion that can see the first is not a\n\
         second opinion. Ingest with --to <set>/{into}, then `steamgauge compare-labels \
         --labels {into}`."
    );
    Ok(())
}

fn run_distinct(
    app_id: u32,
    out: &Path,
    count: usize,
    seed: u64,
    to: Option<PathBuf>,
) -> Result<()> {
    let drawn = steamgauge_core::diverse::handout(out, app_id, count, seed)?;
    let path = to.unwrap_or_else(|| {
        PathBuf::from("reference")
            .join("distinct")
            .join(format!("{app_id}.json"))
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    steamgauge_core::whole_file::write(&path, &serde_json::to_vec_pretty(&drawn)?)?;

    let ranked = languages_ranked(&drawn);

    println!("app          {app_id}");
    println!(
        "drawn        {} reviews, least alike first",
        thousands(drawn.len() as u64)
    );
    if let (Some(first), Some(last)) = (drawn.first(), drawn.last()) {
        println!(
            "novelty      {:.2} down to {:.2}",
            first.novelty.min(2.0),
            last.novelty
        );
    }
    println!(
        "languages    {}",
        ranked
            .iter()
            .take(6)
            .map(|(name, count)| format!("{name} {}", thousands(*count as u64)))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("written to   {}", path.display());
    println!(
        "\nThe handout holds review text and is not committed. What is induced from it is a \
         list of\nsubjects with a sentence each, which is."
    );
    Ok(())
}

/// The languages of the drawn reviews with how many each has, the most first and alphabetical
/// between equals.
fn languages_ranked(drawn: &[steamgauge_core::diverse::Handout]) -> Vec<(&str, usize)> {
    let mut languages: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for review in drawn {
        *languages.entry(review.language.as_str()).or_default() += 1;
    }
    let mut ranked: Vec<(&str, usize)> = languages.into_iter().collect();
    ranked.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), *name));
    ranked
}

/// Every set named, or every set that has been labelled twice.
fn read_twice(app_ids: &[u32], reference: &Path, labels: &str) -> Result<Vec<u32>> {
    let wanted: Vec<u32> = if app_ids.is_empty() {
        labelled_with(reference, None)?
            .into_iter()
            .filter(|app_id| {
                reference
                    .join(app_id.to_string())
                    .join(labels)
                    .join("labels.json")
                    .is_file()
            })
            .collect()
    } else {
        app_ids.to_vec()
    };
    if wanted.is_empty() {
        anyhow::bail!(
            "no set under {} has a `{labels}` labelling yet; run `steamgauge second-opinion` first",
            reference.display()
        );
    }
    Ok(wanted)
}

/// Scores the model against what two labellers settled on, and against what they could not.
fn run_ceiling(app_ids: &[u32], out: &Path, reference: &Path) -> Result<()> {
    use steamgauge_core::measure::{Role, SPLIT_SEED, role};

    let wanted = read_twice(app_ids, reference, "second")?;

    // Pooled apart, because a figure over games the model trained on is not a measurement of
    // anything and averaging it in would hide the one figure that is.
    let mut pooled: Vec<(Role, steamgauge_core::measure::Ceiling, usize)> = vec![
        (
            Role::HeldOut,
            steamgauge_core::measure::Ceiling::default(),
            0,
        ),
        (
            Role::Validation,
            steamgauge_core::measure::Ceiling::default(),
            0,
        ),
        (Role::Train, steamgauge_core::measure::Ceiling::default(), 0),
    ];

    println!(
        "{:>9} {:<11} {:>7} {:>10} {:>8}  where they split",
        "app", "was", "claims", "labellers", "model"
    );
    for app_id in wanted {
        let found = match steamgauge_core::measure::ceiling(
            out,
            app_id,
            &reference.join(app_id.to_string()),
        ) {
            // A game read under an older splitter has readings whose indexes name other
            // sentences, and a game never read has none at all. Both are skipped by name
            // rather than stopping the run, so the games that can be scored are.
            Err(
                steamgauge_core::Error::StaleAnchors { .. }
                | steamgauge_core::Error::NoClassifications { .. },
            ) => {
                println!("{app_id:>9} not read by this build");
                continue;
            }
            other => other?,
        };
        let was = role(app_id, SPLIT_SEED);
        if found.compared == 0 {
            println!(
                "{:>9} {:<11} nothing read twice that the model answered",
                app_id,
                was.as_str()
            );
            continue;
        }
        println!(
            "{:>9} {:<11} {:>7} {:>10} {:>8}  {} of {}",
            app_id,
            was.as_str(),
            thousands(found.compared),
            measured_share(found.between_labellers()),
            measured_share(found.against_the_settled()),
            measured_share(found.where_they_split()),
            thousands(found.labellers_split)
        );
        if let Some(slot) = pooled.iter_mut().find(|(which, _, _)| *which == was) {
            slot.1.extend(&found);
            slot.2 += 1;
        }
    }

    for (was, found, games) in &pooled {
        print_ceiling_block(*was, found, *games);
    }

    println!(
        "\nOnly the held-out block is a measurement. The model trained on the others, so its
answers there are partly recall, and the validation games chose its threshold.

Within that block, the first figure is the ceiling: a model trained on one labeller's
reading cannot be more right than two labellers manage with each other, so the second
figure is what it scores out of the first and not out of a hundred. Where the two
labellers disagree there is no single right answer, and the third figure is a floor
rather than a score. Every figure is over the claims the model answered, and the ones
it declined are not counted as errors because it did not make one."
    );
    Ok(())
}

/// One role's pooled ceiling: what the labellers managed, and what the model managed of that.
fn print_ceiling_block(
    was: steamgauge_core::measure::Role,
    found: &steamgauge_core::measure::Ceiling,
    games: usize,
) {
    use steamgauge_core::measure::Role;

    if found.compared == 0 {
        return;
    }

    println!(
        "\n{} games the model {}, {} claims read twice and answered",
        thousands(games as u64),
        match was {
            Role::HeldOut => "never saw",
            Role::Validation => "chose its threshold on",
            Role::Train => "trained on",
        },
        thousands(found.compared)
    );
    println!(
        "  the two labellers reached the same subject on {} of them, {}",
        thousands(found.labellers_agreed),
        measured_share(found.between_labellers())
    );
    println!(
        "  on those, the model agrees {}{}",
        measured_share(found.against_the_settled()),
        found.interval().map_or_else(String::new, |(low, high)| {
            format!(", somewhere in [{low:.3}, {high:.3}]")
        })
    );
    println!(
        "  on the {} they split, it lands on one of their two answers {}",
        thousands(found.labellers_split),
        measured_share(found.where_they_split())
    );
}

fn run_compare_labels(
    app_ids: &[u32],
    reference: &Path,
    base: Option<&str>,
    labels: &str,
) -> Result<()> {
    let base_of = |dir: &Path| {
        base.map_or_else(
            || dir.join("labels.json"),
            |base| dir.join(base).join("labels.json"),
        )
    };
    let mut wanted = read_twice(app_ids, reference, labels)?;
    if app_ids.is_empty() {
        wanted.retain(|app_id| base_of(&reference.join(app_id.to_string())).is_file());
    }

    let table = |found: &steamgauge_core::reliability::Reliability| {
        println!(
            "\n  {:<14} {:>9} {:>8}   commonest split",
            "field", "agreed", "kappa"
        );
        for field in &found.fields {
            let split = field
                .commonest_split
                .as_ref()
                .map_or_else(String::new, |(a, b, count)| {
                    format!("{a} / {b} ({})", thousands(*count))
                });
            let row = format!(
                "  {:<14} {:>9} {:>8}   {split}",
                field.field,
                measured_share(field.rate()),
                field
                    .kappa
                    .map_or_else(|| "-".to_owned(), |k| format!("{k:.2}"))
            );
            println!("{}", row.trim_end());
        }
    };

    let mut every = steamgauge_core::reliability::Paired::default();
    let several = wanted.len() > 1;
    for app_id in wanted {
        let dir = reference.join(app_id.to_string());
        let pairs = steamgauge_core::reliability::paired(
            &base_of(&dir),
            &dir.join(labels).join("labels.json"),
        )?;
        let found = steamgauge_core::reliability::over(&pairs);

        println!("\napp {app_id}");
        println!(
            "  {} claims read twice, {} only once",
            thousands(found.overlap),
            thousands(found.only_first + found.only_second)
        );
        table(&found);
        every.extend(pairs);
    }

    let pooled = steamgauge_core::reliability::over(&every);
    if several {
        println!(
            "\npooled over every set, {} claims read twice",
            thousands(pooled.overlap)
        );
        table(&pooled);
    }

    // The contested flag is the one field with no way to check itself, and the one the reports
    // lean on hardest. This is the check.
    let contested = &pooled.contested;
    println!(
        "\n  contested: the first labeller flagged {}, the second {}",
        measured_share(contested.first_share),
        measured_share(contested.second_share)
    );
    println!(
        "  on the {} claims neither flagged, they agree on the subject {} of the time",
        thousands(contested.clear),
        measured_share(contested.clear_rate())
    );
    println!(
        "  on the {} claims either flagged, {}",
        thousands(contested.flagged),
        measured_share(contested.flagged_rate())
    );

    println!(
        "\nKappa is agreement beyond what these two labellers' own habits would produce by \
         chance.\nA corpus is mostly `verdict` and `offtopic`, so two labellers who never read \
         a claim\nwould still agree most of the time; the percentage alone cannot tell you that \
         apart\nfrom reading. Below about 0.4 the two are not labelling the same thing.\n\n\
         The contested lines are the sheet's definition of the flag being tested. It says a \
         claim is\ncontested when two subjects fit and the rules do not settle which, so a \
         claim neither\nlabeller flagged should be one they agree on. Where they do and the \
         flag is still\nreached for at very different rates, the flag is recording how sure \
         each labeller felt\nrather than anything about the claim, and the reports must not \
         read it as the latter."
    );
    Ok(())
}

fn run_measure_claims(
    app_ids: &[u32],
    out: &Path,
    reference: &Path,
    labels: Option<&str>,
) -> Result<()> {
    let mut every = Vec::new();

    for &app_id in app_ids {
        let mut set = reference.join(app_id.to_string());
        if let Some(which) = labels {
            set = set.join(which);
        }
        let found = steamgauge_core::measure::agreement(out, app_id, &set)?;

        println!("\napp {app_id}");
        println!(
            "  {} labelled claims found in the readings, {} answered, {} declined ({})",
            thousands(found.matched),
            thousands(found.answered),
            thousands(found.declined),
            measured_share(found.declined_share())
        );
        if found.unjoined > 0 {
            println!(
                "  {} labelled claims have no claim holding their words in this download (cut \
                 differently by this build, edited or removed), so no reading corresponds to them",
                thousands(found.unjoined)
            );
        }
        println!(
            "  {} agreement on what it answered, macro F1 {}",
            measured_share(found.rate()),
            found
                .macro_f1()
                .map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"))
        );
        println!("  {} of polarity", measured_share(found.polarity_rate()));
        #[expect(
            clippy::cast_precision_loss,
            reason = "reference sets are thousands of claims"
        )]
        {
            let share = |part: u64, whole: u64| (whole > 0).then(|| part as f64 / whole as f64);
            println!(
                "  split by how the labeller called it: {} on {} clear-cut, {} on {} contested",
                measured_share(share(found.clear_agreed, found.clear_answered)),
                thousands(found.clear_answered),
                measured_share(share(found.contested_agreed, found.contested_answered)),
                thousands(found.contested_answered)
            );
        };

        let mut ranked: Vec<&steamgauge_core::measure::SubjectAgreement> = found
            .subjects
            .iter()
            .filter(|subject| subject.labelled > 0)
            .collect();
        ranked.sort_by(|left, right| {
            right
                .f1()
                .unwrap_or(0.0)
                .total_cmp(&left.f1().unwrap_or(0.0))
        });
        println!(
            "\n  {:<26} {:>8} {:>10} {:>8} {:>7}  most often read as",
            "subject", "labelled", "precision", "recall", "F1"
        );
        for subject in ranked {
            println!(
                "  {:<26} {:>8} {:>10} {:>8} {:>7}  {}",
                subject.label,
                thousands(subject.labelled),
                measured_share(subject.precision()),
                measured_share(subject.recall()),
                subject
                    .f1()
                    .map_or_else(|| "-".to_owned(), |v| format!("{v:.2}")),
                subject
                    .mistaken_for
                    .map_or_else(String::new, |(label, count)| {
                        format!("{label} ({})", thousands(count))
                    })
            );
        }
        every.push(found);
    }

    if every.len() > 1 {
        print_pooled(&mut std::io::stdout(), &every)?;
    }
    print_what_these_figures_are(&mut std::io::stdout(), labels)?;
    Ok(())
}

/// The figure that has to match what training reported for the same games.
///
/// Per game it cannot: each is a few hundred claims and they range twenty points apart.
/// Pooled, a gap of more than a point or so means the tool and the trainer are not asking the
/// model the same question, and that has happened, silently, with every answer looking
/// plausible.
fn print_pooled(
    out: &mut impl std::io::Write,
    every: &[steamgauge_core::measure::ClaimAgreement],
) -> std::io::Result<()> {
    let found = steamgauge_core::measure::pooled(every);
    #[expect(
        clippy::cast_precision_loss,
        reason = "reference sets are thousands of claims"
    )]
    let answered = (found.matched > 0).then(|| found.answered as f64 / found.matched as f64);
    writeln!(
        out,
        "\npooled over {} games: {} labelled claims, {} answered ({}), {} agreement, macro F1 {}",
        thousands(every.len() as u64),
        thousands(found.matched),
        thousands(found.answered),
        measured_share(answered),
        measured_share(found.rate()),
        found
            .macro_f1()
            .map_or_else(|| "-".to_owned(), |v| format!("{v:.3}"))
    )?;
    writeln!(
        out,
        "  training reports the same thing for the same games; more than a point apart means\n  \
         the two are not asking the model the same question."
    )?;
    let beyond = found.beyond_the_first;
    if beyond.labelled + beyond.read > 0 {
        writeln!(
            out,
            "beyond each claim's first subject: labels give {}, the reader names {}, {} agree \
             (precision {}, recall {})",
            thousands(beyond.labelled),
            thousands(beyond.read),
            thousands(beyond.agreed),
            measured_share(beyond.precision()),
            measured_share(beyond.recall())
        )?;
    }
    Ok(())
}

/// The one paragraph that decides whether a reader may call these numbers accuracy.
fn print_what_these_figures_are(
    out: &mut impl std::io::Write,
    labels: Option<&str>,
) -> std::io::Result<()> {
    if labels.is_some_and(|labels| {
        Path::new(labels).parent() == Some(Path::new(steamgauge_core::gold::GOLD))
    }) {
        writeln!(
            out,
            "\nThese are ACCURACY figures. The labels were adjudicated by a person, so what is\n\
             measured is whether the model is right rather than whether two models are\n\
             consistent. This is the only measurement in this tool that may be called that,\n\
             and it is worth exactly as much as the adjudication behind it."
        )?;
        return Ok(());
    }
    writeln!(
        out,
        "\nThese are AGREEMENT figures, not accuracy. The labels were produced by a model, so\n\
         this measures consistency between two models rather than correctness. Two models can\n\
         agree and both be wrong, most easily on sarcasm and on the boundaries between\n\
         subjects, which is exactly where this one is weakest.\n\n\
         Where a person has adjudicated a set, `--labels gold/<name>` scores against that \
         instead."
    )?;
    Ok(())
}

fn run_ingest_claims(
    app_id: u32,
    from: &Path,
    sheet: Option<&str>,
    by: &str,
    to: Option<PathBuf>,
) -> Result<()> {
    if by.trim().is_empty() {
        anyhow::bail!(
            "--by names the labeller and cannot be empty. An unattributed label is exactly \
             what this field exists to prevent: two models disagree with each other about as \
             often as either disagrees with the truth."
        );
    }
    let dir = to.unwrap_or_else(|| {
        PathBuf::from("reference")
            .join("claims")
            .join(app_id.to_string())
    });
    let sheet = steamgauge_core::claimset::Sheet {
        taxonomy: sheet.map_or_else(steamgauge_core::taxonomy::sheet, ToOwned::to_owned),
        produced_by: by.trim().to_owned(),
    };
    let (labels, report) = steamgauge_core::claimset::ingest(&dir, from, &sheet)?;

    let mut subjects: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut polarity: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut contested = 0;
    let mut miscut = 0;
    for label in &labels {
        *subjects.entry(label.subject.as_str()).or_default() += 1;
        *polarity.entry(label.polarity.as_str()).or_default() += 1;
        contested += usize::from(label.ambiguous);
        miscut += usize::from(label.split_wrong);
    }
    let mut ranked: Vec<(&str, usize)> = subjects.into_iter().collect();
    ranked.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), *name));

    println!("app          {app_id}");
    println!("accepted     {} claims", thousands(report.accepted as u64));
    if report.kept > 0 {
        println!(
            "kept         {} labels already in the set, for claims these files do not answer",
            thousands(report.kept as u64)
        );
    }
    println!("contested    {}", thousands(contested as u64));
    println!("mis-split    {}", thousands(miscut as u64));
    println!(
        "polarity     {}",
        ["praise", "complaint", "neutral"]
            .iter()
            .map(|name| {
                format!(
                    "{name} {}",
                    thousands(polarity.get(name).copied().unwrap_or(0) as u64)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "commonest    {}",
        ranked
            .iter()
            .take(6)
            .map(|(name, count)| format!("{name} {}", thousands(*count as u64)))
            .collect::<Vec<_>>()
            .join(", ")
    );

    if !report.is_clean() {
        println!("\nnot clean:");
        if !report.missing.is_empty() {
            println!(
                "  {} claims drawn but never labelled",
                thousands(report.missing.len() as u64)
            );
            for one in report.missing.iter().take(8) {
                println!("    {one}");
            }
        }
        if !report.unknown.is_empty() {
            println!(
                "  {} labels naming a claim nobody drew",
                thousands(report.unknown.len() as u64)
            );
        }
        if !report.rejected.is_empty() {
            println!(
                "  {} labels the sheet does not offer",
                thousands(report.rejected.len() as u64)
            );
            for one in report.rejected.iter().take(8) {
                println!("    {one}");
            }
        }
    }
    Ok(())
}

fn run_brief(to: &Path) -> Result<()> {
    use steamgauge_core::taxonomy::{Unit, labelling_brief};

    let sheets = [
        ("labelling-brief.txt", Unit::Review),
        ("claim-brief.txt", Unit::Claim),
    ];
    // A file path names one sheet, which is what a caller who wants only the review sheet
    // asks for. A directory gets both, because the two drift apart the moment one is
    // regenerated without the other.
    if to.extension().is_some() {
        std::fs::write(to, labelling_brief(Unit::Review))?;
        println!("brief    {}", to.display());
        return Ok(());
    }
    std::fs::create_dir_all(to)?;
    for (name, unit) in sheets {
        let path = to.join(name);
        std::fs::write(&path, labelling_brief(unit))?;
        println!("brief    {}", path.display());
    }
    let induction = to.join("induction-brief.txt");
    std::fs::write(&induction, steamgauge_core::taxonomy::induction_brief())?;
    println!("brief    {}", induction.display());
    Ok(())
}

/// Whether a download that has moved on to `file` says so: once for each file, as it begins.
fn is_new_file(announced: &mut String, file: &str) -> bool {
    if announced == file {
        return false;
    }
    file.clone_into(announced);
    true
}

/// Whether a progress line was left unfinished on the terminal, which a line of its own ends.
const fn leaves_a_line_open(interactive: bool, announced: &str) -> bool {
    interactive && !announced.is_empty()
}

/// Whether `done` texts are far enough past the last line said to say another, and if so,
/// remembers it. A pipe to a log gets a line each so often, not one for every batch.
const fn worth_a_text_line(done: u64, last_line: &mut u64) -> bool {
    if done - *last_line >= PROGRESS_EVERY_TEXTS {
        *last_line = done;
        return true;
    }
    false
}

/// The subjects a neighbour draw was limited to, or none for every rare subject.
fn only_of(only: &[String]) -> Option<&[String]> {
    (!only.is_empty()).then_some(only)
}

/// Adds what one game's neighbour draw found for each rare subject to the totals: how many were
/// drawn, and the widest and narrowest margins, which a subject with nothing drawn has none of.
fn add_margins(
    by_subject: &mut std::collections::BTreeMap<&'static str, (usize, f32, f32)>,
    found: &[(&'static str, usize, f32, f32)],
) {
    for &(subject, count, widest, narrowest) in found {
        let entry = by_subject
            .entry(subject)
            .or_insert((0, f32::NEG_INFINITY, f32::INFINITY));
        entry.0 += count;
        if count > 0 {
            entry.1 = entry.1.max(widest);
            entry.2 = entry.2.min(narrowest);
        }
    }
}

/// What a neighbour draw wrote over every game, or why it wrote nothing.
fn say_drawn(
    out: &mut impl std::io::Write,
    reports: &[steamgauge_core::claimset::DrawReport],
) -> Result<()> {
    let asked: usize = reports.iter().map(|report| report.claims).sum();
    if asked == 0 {
        anyhow::bail!("nothing drawn; read these games with a current reader first");
    }
    writeln!(
        out,
        "\ndrawn      {:>4} reviews {:>5} claims {:>3} batches",
        thousands(reports.iter().map(|report| report.reviews).sum::<usize>() as u64),
        thousands(asked as u64),
        thousands(reports.iter().map(|report| report.batches).sum::<usize>() as u64)
    )?;
    Ok(())
}

/// Fetches the encoder if the cache lacks it and loads it. It says what it is doing.
async fn load_encoder(
    model_dir: Option<PathBuf>,
    encoder: steamgauge_core::Encoder,
    precision: steamgauge_core::model::Precision,
) -> Result<steamgauge_core::Embedder> {
    let cache = model_dir.unwrap_or_else(steamgauge_core::model::default_cache_dir);
    let interactive = std::io::stderr().is_terminal();

    eprintln!("model:       {} {}", encoder.id(), precision.as_str());
    eprintln!("model cache: {}", cache.display());
    let mut announced = String::new();
    steamgauge_core::model::ensure(&cache, encoder, precision, |progress| {
        if is_new_file(&mut announced, progress.file) {
            eprintln!("  downloading {}", progress.file);
        }
        if interactive {
            let mut err = std::io::stderr();
            let _ = write!(
                err,
                "\r    {} MB{}   ",
                thousands(progress.downloaded / 1_048_576),
                progress.total.map_or(String::new(), |t| format!(
                    " of {} MB",
                    thousands(t / 1_048_576)
                ))
            );
            let _ = err.flush();
        }
    })
    .await?;
    if leaves_a_line_open(interactive, &announced) {
        eprintln!();
    }
    Ok(steamgauge_core::Embedder::load(&cache, encoder, precision)?)
}

/// How a neighbour draw searches: which encoder, how, and for which subjects.
struct NeighbourDraw {
    model_dir: Option<PathBuf>,
    encoder: steamgauge_core::Encoder,
    precision: steamgauge_core::model::Precision,
    embed_batch: usize,
    only: Vec<String>,
}

async fn run_rare_claims_by_neighbour(
    app_ids: &[u32],
    out: &Path,
    claims: usize,
    batch_size: usize,
    reference: &Path,
    how: NeighbourDraw,
) -> Result<()> {
    refuse_held_back(app_ids)?;
    for &app_id in app_ids {
        steamgauge_core::embed::latest_snapshot(out, app_id)?;
    }
    let interactive = std::io::stderr().is_terminal();
    let mut embedder = load_encoder(how.model_dir, how.encoder, how.precision).await?;
    let embed_batch = how.embed_batch;

    let neighbours = steamgauge_core::rare_subjects::Neighbours::from_reference(
        &mut |texts: &[String]| embedder.embed(texts),
        reference,
        embed_batch,
        only_of(&how.only),
    )?;
    let (queries, against) = neighbours.queries_per_subject();
    eprintln!("searching with the labelled claims of each rare subject:");
    for (subject, count) in queries {
        eprintln!("  {subject:<16} {:>5}", thousands(count as u64));
    }
    eprintln!(
        "  and {} labelled claims of the common subjects voting against",
        thousands(against as u64)
    );

    let mut reports = Vec::new();
    let mut by_subject: std::collections::BTreeMap<&str, (usize, f32, f32)> =
        std::collections::BTreeMap::new();
    for &app_id in app_ids {
        let dir = reference.join(app_id.to_string());
        eprintln!("embedding app {app_id} on {}", embedder.device());
        let mut last_line = 0;
        let found = steamgauge_core::rare_subjects::draw_by_neighbour(
            &mut |texts: &[String]| embedder.embed(texts),
            &neighbours,
            out,
            app_id,
            &dir,
            claims,
            embed_batch,
            |seen| {
                let line = format!("  {} claims", thousands(seen));
                if interactive {
                    let mut err = std::io::stderr();
                    let _ = write!(err, "\r{line}   ");
                    let _ = err.flush();
                } else if worth_a_text_line(seen, &mut last_line) {
                    eprintln!("{line}");
                }
            },
        )?;
        if interactive {
            eprintln!();
        }
        add_margins(&mut by_subject, &found.by_subject);
        if found.drawn.is_empty() {
            println!("{app_id:<10} nothing that is not already labelled");
            continue;
        }
        let report =
            steamgauge_core::claimset::write_set(&dir.join("retrieved"), &found.drawn, batch_size)?;
        println!(
            "{:<10} {:>4} reviews {:>5} claims {:>3} batches, from {} claims read",
            app_id,
            thousands(report.reviews as u64),
            thousands(report.claims as u64),
            thousands(report.batches as u64),
            thousands(found.claims_seen)
        );
        reports.push(report);
    }

    say_drawn(&mut std::io::stdout(), &reports)?;
    say_margins(&mut std::io::stdout(), &by_subject, reference)?;
    Ok(())
}

/// What a neighbour draw found for each rare subject across every game drawn, and how to read
/// it.
fn say_margins(
    out: &mut impl std::io::Write,
    by_subject: &std::collections::BTreeMap<&str, (usize, f32, f32)>,
    reference: &Path,
) -> std::io::Result<()> {
    writeln!(
        out,
        "\nwhat was drawn for each subject, and by what margin over the nearest common subject.\n\
         The narrowest is the figure to read: below zero, the game barely holds the subject,\n\
         and those labels will mostly say `gameplay`"
    )?;
    writeln!(
        out,
        "  {:<16} {:>6} {:>8} {:>10}",
        "subject", "drawn", "widest", "narrowest"
    )?;
    for (subject, (count, widest, narrowest)) in by_subject {
        if *count == 0 {
            writeln!(out, "  {subject:<16} {:>6}", thousands(*count as u64))?;
        } else {
            writeln!(
                out,
                "  {subject:<16} {:>6} {widest:>+8.3} {narrowest:>+10.3}",
                thousands(*count as u64)
            )?;
        }
    }
    writeln!(
        out,
        "\nA neighbour is a candidate and the labeller decides. Ingest each with `steamgauge\n\
         ingest-claims <app id> --from <dir> --by <model> --to {}/<app id>/retrieved`.\n\
         Every row lands as subset `retrieved`, which trains the model and measures nothing.",
        reference.display()
    )
}

async fn run_embed(
    app_id: u32,
    out: &Path,
    batch_size: usize,
    model_dir: Option<PathBuf>,
    encoder: steamgauge_core::Encoder,
    precision: steamgauge_core::model::Precision,
    unit: steamgauge_core::taxonomy::Unit,
) -> Result<()> {
    // Before the model, which on a first run is a download, and which a game that was never
    // crawled has no use for.
    steamgauge_core::embed::latest_snapshot(out, app_id)?;
    let interactive = std::io::stderr().is_terminal();
    let mut embedder = load_encoder(model_dir, encoder, precision).await?;
    eprintln!("embedding app {app_id} on {}", embedder.device());
    let mut last_line = 0;
    let report =
        steamgauge_core::embed_corpus(&mut embedder, out, app_id, batch_size, unit, |progress| {
            let line = format!(
                "  {} of {} distinct texts",
                thousands(progress.embedded),
                thousands(progress.unique_texts)
            );
            if interactive {
                let mut err = std::io::stderr();
                let _ = write!(err, "\r{line}   ");
                let _ = err.flush();
            } else if worth_a_text_line(progress.embedded, &mut last_line) {
                eprintln!("{line}");
            }
        })?;
    if interactive {
        eprintln!();
    }

    println!("app {}", report.app_id);
    println!("  device         {}", report.device);
    println!("  reviews        {}", thousands(report.reviews));
    println!("  distinct texts {}", thousands(report.unique_texts));
    println!(
        "  deduped        {}",
        report
            .dedupe_rate()
            .map_or_else(|| "n/a".to_owned(), percent)
    );
    println!("  dimensions     {}", thousands(report.dim as u64));
    println!("  elapsed        {}", elapsed(report.elapsed));
    println!(
        "  size           {} MB",
        thousands(report.bytes / 1_048_576)
    );
    println!("  embeddings     {}", report.path.display());
    println!("\njoin to the capture on sha256(review) = text_sha256");
    Ok(())
}

/// A client that says when Valve refuses it and how long it will wait. The wait can run to
/// minutes, and a crawl that stops printing for minutes reads as a hang.
/// Every game with a capture under `out`.
fn captured_games(out: &Path) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(out) else {
        return Vec::new();
    };
    entries
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_prefix("appid=")?
                .parse()
                .ok()
        })
        .filter(|&app_id| {
            // A removed game's folder stays, holding lock files alone.
            !matches!(
                steamgauge_core::embed::latest_snapshot(out, app_id),
                Err(steamgauge_core::Error::NoCapture { .. })
            )
        })
        .collect()
}

/// Asks the store about the games about to be read that nobody has asked about yet.
async fn ask_the_store_where_unknown(app_ids: &[u32], out: &Path) -> Result<()> {
    let unknown: Vec<u32> = app_ids
        .iter()
        .copied()
        .filter(|app_id| {
            steamgauge_core::facts::Facts::load(&out.join(format!("appid={app_id}"))).is_none()
        })
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    run_store_facts(&unknown, out, Path::new("reference/claims")).await
}

/// Asks the store whether each game is played only in a headset, and keeps the answer beside
/// the game's capture and its reference sets, wherever either exists. Every captured and every
/// labelled game when none are named.
///
/// A game the store gives no answer for is said and left without one: reading it as a game
/// played on a screen would be a guess recorded as a fact.
async fn run_store_facts(app_ids: &[u32], out: &Path, reference: &Path) -> Result<()> {
    let wanted: Vec<u32> = if app_ids.is_empty() {
        let mut every: std::collections::BTreeSet<u32> =
            steamgauge_core::claimset::labelled_games(reference)?
                .into_iter()
                .collect();
        every.extend(captured_games(out));
        every.into_iter().collect()
    } else {
        app_ids.to_vec()
    };
    let client = steam_client(steamgauge_core::api::DEFAULT_PACE)?;
    let mut unanswered = Vec::new();
    for &app_id in &wanted {
        let Some(headset_only) = client.headset_only(app_id).await else {
            unanswered.push(app_id);
            continue;
        };
        let facts = steamgauge_core::facts::Facts { headset_only };
        for home in [
            out.join(format!("appid={app_id}")),
            reference.join(app_id.to_string()),
        ] {
            if home.is_dir() {
                facts.save(&home)?;
            }
        }
        println!(
            "{app_id:<10} {}",
            if headset_only {
                "played only in a headset"
            } else {
                "not headset-only"
            }
        );
    }
    if !unanswered.is_empty() {
        let named: Vec<String> = unanswered.iter().map(u32::to_string).collect();
        anyhow::bail!(
            "the store gave no answer for {}; nothing is recorded for them",
            named.join(", ")
        );
    }
    Ok(())
}

/// The environment name of the origin a debug build sends its Steam and release-page requests to.
#[cfg(debug_assertions)]
const STAND_IN: &str = "STEAMGAUGE_STAND_IN";

/// `named` unless it is empty, since a request to an empty origin goes nowhere.
#[cfg(any(debug_assertions, test))]
fn stand_in_named(named: Option<String>) -> Option<String> {
    named.filter(|origin| !origin.is_empty())
}

/// The origin that stands in for Steam and GitHub, which the command tests name because a
/// started program has no other way to be told. A release build holds no read of the variable,
/// and the `Refuse a program that reads the stand-in` step of `binaries.yml` holds it to that.
/// It is one function with two blocks, so that no second `stand_in` exists for a mutant to
/// change in a build no test compiles.
#[cfg_attr(
    not(debug_assertions),
    expect(
        clippy::missing_const_for_fn,
        reason = "the debug body reads the environment, which a const fn cannot"
    )
)]
fn stand_in() -> Option<String> {
    #[cfg(debug_assertions)]
    {
        stand_in_named(std::env::var(STAND_IN).ok())
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

fn steam_client(pace: Duration) -> Result<SteamClient> {
    let client = SteamClient::new(pace)?.with_notice(|wait, status| {
        eprintln!(
            "\n  steam answered {status}; asking again in {}s",
            thousands(wait.as_secs())
        );
    });
    Ok(match stand_in() {
        Some(origin) => client.with_api(&origin).with_store(&origin),
        None => client,
    })
}

async fn run_crawl(app_id: u32, options: &CrawlOptions, pace: Duration) -> Result<()> {
    let client = steam_client(pace)?;

    // A crawl of a large corpus runs for hours, so it is often piped to a log, where a
    // carriage-returned progress line becomes one unreadable smear.
    let interactive = std::io::stderr().is_terminal();

    eprintln!("crawling app {app_id}");
    let report = crawl(&client, app_id, options, |progress| {
        let line = format!(
            "  shard {}/{}  {} of {} reviews",
            thousands(progress.shards_done as u64),
            thousands(progress.shards_total as u64),
            thousands(progress.unique),
            thousands(progress.valve_total)
        );
        if interactive {
            let mut err = std::io::stderr();
            let _ = write!(err, "\r{line}   ");
            let _ = err.flush();
        } else if progress.shards_done.is_multiple_of(PROGRESS_EVERY_SHARDS) {
            eprintln!("{line}");
        }
    })
    .await?;
    if interactive {
        eprintln!();
    }

    print_report(&mut std::io::stdout(), &mut std::io::stderr(), &report)?;
    refresh_updates(&client, app_id, &options.out_dir).await;
    Ok(())
}

async fn run_sweep(app_id: u32, out: &Path, pace: Duration) -> Result<()> {
    let client = steam_client(pace)?;
    let interactive = std::io::stderr().is_terminal();

    eprintln!("bringing app {app_id} up to date");
    let never = std::sync::atomic::AtomicBool::new(false);
    let report = crawl::sweep(&client, app_id, out, &never, |progress| {
        if interactive {
            let mut err = std::io::stderr();
            let _ = write!(
                err,
                "\r  page {}  {} reviews   ",
                thousands(u64::from(progress.pages)),
                thousands(progress.rows)
            );
            let _ = err.flush();
        }
    })
    .await?;
    if interactive {
        eprintln!();
    }

    println!("app {}", report.app_id);
    println!(
        "  since        {}",
        steamgauge_core::time::day(report.watermark)
    );
    println!("  pages        {}", thousands(u64::from(report.pages)));
    println!(
        "  fetched      {} reviews, {} new and {} edited",
        thousands(report.rows),
        thousands(report.new),
        thousands(report.edited)
    );
    println!(
        "  held         {} of Valve's {}, {}",
        thousands(report.unique),
        thousands(report.valve_total),
        report
            .coverage()
            .map_or_else(|| "coverage not applicable".to_owned(), percent)
    );
    if report.stop != StopReason::Exhausted {
        println!(
            "  stopped      {}, so the tail past the watermark was not fully walked",
            report.stop.as_str()
        );
    }
    println!("  elapsed      {}", elapsed(report.elapsed));
    println!("  capture      {}", report.dir.display());
    refresh_updates(&client, app_id, out).await;
    if report.rows > 0 {
        println!(
            "\nThe readings describe the capture as it was. Read it again to count what arrived."
        );
    }
    Ok(())
}

/// Asks Steam for what the game's developer has posted and keeps it beside the reviews. Best
/// effort: reviews already fetched are the job, and a game whose updates Steam will not list
/// keeps whatever was kept before.
async fn refresh_updates(client: &SteamClient, app_id: u32, out: &Path) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        });
    match steamgauge_core::updates::refresh(client, app_id, out, now).await {
        Ok(kept) => println!(
            "  updates      {} of the developer's {} posts on Steam",
            thousands(kept.updates().len() as u64),
            thousands(kept.posts.len() as u64)
        ),
        Err(error) => println!("  updates      not asked again: {error}"),
    }
}

fn print_report(
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
    report: &CrawlReport,
) -> std::io::Result<()> {
    writeln!(out, "app {}  ({})", report.app_id, report.review_score_desc)?;
    if report.resumed {
        writeln!(out, "  mode         resumed an unfinished crawl")?;
    }
    writeln!(out, "  shards       {}", thousands(report.shards as u64))?;
    writeln!(out, "  pages        {}", thousands(u64::from(report.pages)))?;
    writeln!(out, "  unique       {}", thousands(report.unique))?;
    writeln!(
        out,
        "  duplicates   {} (this run)",
        thousands(report.duplicates_this_run)
    )?;
    writeln!(
        out,
        "  valve total  {}  ({} up / {} down)",
        thousands(report.valve_total),
        thousands(report.valve_positive),
        thousands(report.valve_negative)
    )?;
    writeln!(
        out,
        "  coverage     {}",
        report
            .coverage()
            .map_or_else(|| "not applicable".to_owned(), percent)
    )?;
    writeln!(out, "  elapsed      {}", elapsed(report.elapsed))?;
    writeln!(out, "  capture      {}", report.dir.display())?;
    if report.shards_restarted > 0 {
        writeln!(
            out,
            "  restarted    {} (steam stopped serving early; walked again)",
            thousands(report.shards_restarted as u64)
        )?;
    }

    if report.shards_short > 0 {
        writeln!(
            err,
            "\nwarning: {} window(s) stayed short of Valve's own count after every attempt \
             and were left unfinished rather than counted. Run the same command again to \
             walk them.",
            thousands(report.shards_short as u64)
        )?;
    } else if !report.complete {
        writeln!(
            err,
            "\nwarning: some shards did not finish. Completed shards are on disk; \
             run the same command again to continue."
        )?;
    }
    Ok(())
}

/// A duration at the length a real run takes.
///
/// A million-review crawl is several hours, and "11455.3s" is a number the reader has to do
/// arithmetic on before it means anything.
fn elapsed(taken: Duration) -> String {
    let seconds = taken.as_secs();
    if seconds < 60 {
        return format!("{:.1}s", taken.as_secs_f64());
    }
    let (hours, minutes, seconds) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if hours > 0 {
        format!("{}h {minutes:02}m {seconds:02}s", thousands(hours))
    } else {
        format!("{}m {seconds:02}s", thousands(minutes))
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{
        Cli, Command, MEASURING, MEASURING_HEADING, Model, command, elapsed, measured_share,
        part_of, stand_in_named,
    };

    #[test]
    fn a_measured_share_keeps_one_decimal() {
        assert_eq!(measured_share(Some(0.8149)), "81.5%");
        assert_eq!(measured_share(Some(0.31)), "31.0%");
        assert_eq!(measured_share(None), "-");
    }

    #[test]
    fn a_part_of_nothing_reads_n_a_and_any_other_part_reads_by_the_rule() {
        assert_eq!(part_of(0, 0), "n/a");
        assert_eq!(part_of(2, 5), "40%");
        assert_eq!(part_of(1, 1_000), "0.1%");
        assert_eq!(part_of(0, 5), "0%");
    }

    /// A flag's value must name the library's own value for it: every variant is tried, so none
    /// can be answered by a default.
    #[test]
    fn each_flag_value_names_its_own_library_value() {
        use steamgauge_core::{Encoder, model::Precision, read::Depth, taxonomy::Unit};

        use super::{Grain, Reading};

        assert_eq!(Precision::from(super::Precision::Fp16), Precision::Float16);
        assert_eq!(Precision::from(super::Precision::Fp32), Precision::Float32);
        assert_eq!(Encoder::from(Model::E5Small), Encoder::E5Small);
        assert_eq!(Encoder::from(Model::E5Base), Encoder::E5Base);
        assert_eq!(Encoder::from(Model::ArcticM2), Encoder::ArcticMediumV2);
        assert_eq!(Encoder::from(Model::GteBase), Encoder::GteBase);
        assert_eq!(Unit::from(Grain::Claim), Unit::Claim);
        assert_eq!(Unit::from(Grain::Review), Unit::Review);
        assert_eq!(Depth::from(Reading::Deep), Depth::Deep);
        assert_eq!(Depth::from(Reading::Shallow), Depth::Shallow);
    }

    #[test]
    fn a_command_names_the_library_it_works_in_or_none() {
        let library = |args: &[&str]| {
            Cli::parse_from(args)
                .command
                .unwrap()
                .library()
                .map(std::path::Path::to_path_buf)
        };
        assert_eq!(
            library(&["steamgauge", "crawl", "5", "--out", "somewhere"]),
            Some("somewhere".into())
        );
        assert_eq!(library(&["steamgauge", "update"]), None);
    }

    #[test]
    fn a_crawl_resumes_unless_it_is_told_to_restart() {
        let options = |restart| super::crawl_options("out".into(), 3, 40, restart);
        assert!(options(false).resume);
        assert!(!options(true).resume);
        assert_eq!(options(false).out_dir, std::path::Path::new("out"));
        assert_eq!(options(false).concurrency, 3);
        assert_eq!(options(false).shard_target, 40);
    }

    #[test]
    fn every_flag_of_a_read_reaches_its_options() {
        use steamgauge_core::read::Depth;

        use super::Reading;

        let options = super::read_options(
            "lib".into(),
            7,
            64,
            Some("french".into()),
            Reading::Shallow,
            0.5,
            true,
        );
        assert_eq!(options.out_dir, std::path::Path::new("lib"));
        assert_eq!(options.top_helpful, 7);
        assert_eq!(options.batch_size, 64);
        assert_eq!(options.language.as_deref(), Some("french"));
        assert_eq!(options.depth, Depth::Shallow);
        assert!((options.card_share - 0.5).abs() < f64::EPSILON);
        assert!(options.afresh);

        let plain = super::read_options("lib".into(), 7, 64, None, Reading::Deep, 1.0, false);
        assert_eq!(plain.language, None);
        assert_eq!(plain.depth, Depth::Deep);
        assert!(!plain.afresh);
    }

    #[test]
    fn a_long_step_speaks_every_two_seconds() {
        use std::time::Duration;

        use super::is_time_to_tell;

        assert!(!is_time_to_tell(Duration::ZERO));
        assert!(!is_time_to_tell(Duration::from_millis(1_999)));
        assert!(is_time_to_tell(Duration::from_secs(2)));
        assert!(is_time_to_tell(Duration::from_secs(3)));
    }

    #[test]
    fn a_download_is_said_when_it_is_time_or_it_is_done() {
        use std::time::Duration;

        use super::download_line;

        let soon = Duration::ZERO;
        let late = Duration::from_secs(3);
        assert_eq!(download_line(soon, 5, Some(10)), None);
        assert_eq!(download_line(soon, 5, None), None);
        assert_eq!(
            download_line(late, 5, Some(10)).as_deref(),
            Some("  download  5 of 10 bytes")
        );
        assert_eq!(
            download_line(soon, 10, Some(10)).as_deref(),
            Some("  download  10 of 10 bytes")
        );
        assert_eq!(
            download_line(late, 1_234, None).as_deref(),
            Some("  download  1,234 bytes")
        );
    }

    #[test]
    fn points_left_out_of_an_export_are_said_only_when_there_are_some() {
        use super::left_out_line;

        assert_eq!(left_out_line(0), None);
        assert_eq!(
            left_out_line(1).as_deref(),
            Some("  left out   1 points of reviews edited since they were read")
        );
        assert_eq!(
            left_out_line(1_234).as_deref(),
            Some("  left out   1,234 points of reviews edited since they were read")
        );
    }

    #[test]
    fn the_clients_are_set_in_columns_two_spaces_wider_than_their_longest() {
        let lines = super::client_lines(&[
            ("a", "Alpha", "one".to_owned()),
            ("claude", "B", "two".to_owned()),
        ]);
        assert_eq!(
            lines,
            [
                format!("a{}Alpha  one", " ".repeat(7)),
                format!("claude  B{}two", " ".repeat(6))
            ]
        );
    }

    #[test]
    fn the_reader_is_explained_by_the_processor_or_by_the_card() {
        use steamgauge_core::card::Card;

        use super::reader_reason;

        let processor = "this build reads on the processor";
        let own = Card {
            bytes: 8_000_000_000,
            shared: false,
        };
        let shared = Card {
            bytes: 24_000_000_000,
            shared: true,
        };
        assert_eq!(reader_reason(None, false), processor);
        assert_eq!(reader_reason(Some(own), false), processor);
        assert_eq!(reader_reason(Some(own), true), "a 8 GB card");
        assert_eq!(
            reader_reason(Some(shared), true),
            "a 24 GB card, shared with the processor"
        );
        assert_eq!(reader_reason(None, true), "no card reported");
    }

    /// A download line comes at the first chunk of each file and then once per ten megabytes.
    #[test]
    fn a_download_is_said_once_per_ten_megabytes_of_each_file() {
        use super::worth_saying;

        let mut shown = (String::new(), 0);
        assert!(worth_saying(&mut shown, "model.onnx", 0));
        assert!(!worth_saying(&mut shown, "model.onnx", 9_999_999));
        assert!(worth_saying(&mut shown, "model.onnx", 10_000_000));
        assert!(!worth_saying(&mut shown, "model.onnx", 19_999_999));
        assert!(worth_saying(&mut shown, "model.onnx", 25_000_000));
        assert!(!worth_saying(&mut shown, "model.onnx", 29_999_999));
        assert!(worth_saying(&mut shown, "tokenizer.json", 29_999_999));
        assert!(!worth_saying(&mut shown, "tokenizer.json", 29_999_999));
    }

    #[test]
    fn what_the_model_was_asked_is_said_only_when_it_was_asked_something() {
        use super::{asked_line, kept_line};

        assert_eq!(asked_line(0, 0, 10), None);
        assert_eq!(asked_line(5, 0, 0), None);
        assert_eq!(
            asked_line(4, 0, 5).as_deref(),
            Some("asked        4 of them (20% of the corpus was written before)")
        );
        // The answers kept from the last reading were not written before either.
        assert_eq!(
            asked_line(3, 1, 5).as_deref(),
            Some("asked        3 of them (20% of the corpus was written before)")
        );
        assert_eq!(kept_line(0), None);
        assert_eq!(
            kept_line(1_200).as_deref(),
            Some("kept         1,200 answers from the last reading, their reviews unchanged")
        );
    }

    #[test]
    fn a_read_announces_each_twenty_five_thousand_claims_once() {
        use super::announcement;

        assert_eq!(announcement(24_999, 0), None);
        assert_eq!(announcement(25_000, 0), Some(1));
        assert_eq!(announcement(30_000, 1), None);
        assert_eq!(announcement(50_000, 1), Some(2));
        assert_eq!(announcement(10, 5), None);
    }

    #[test]
    fn a_read_gives_its_rate_only_when_it_has_one() {
        use std::time::Duration;

        use super::took_line;

        let seconds = Duration::from_secs;
        assert_eq!(
            took_line(seconds(10), 100),
            "took         10.0s (10 claims a second)"
        );
        assert_eq!(took_line(seconds(10), 5), "took         10.0s");
        assert_eq!(took_line(seconds(0), 5), "took         0.0s");
        assert_eq!(took_line(seconds(10), 0), "took         10.0s");
    }

    #[test]
    fn the_subjects_listed_are_the_mentioned_ones_most_mentioned_first() {
        use steamgauge_core::read::SubjectCount;

        let subject = |id: &str, mention_reviews| SubjectCount {
            id: id.to_owned(),
            label: id.to_owned(),
            mention_reviews,
            primary_reviews: 0,
            claims: 0,
            praised: 0,
            criticised: 0,
            mixed: 0,
            top_mention_reviews: 0,
            positive_mentions: 0,
        };
        let subjects = [subject("a", 0), subject("b", 3), subject("c", 5)];
        let listed: Vec<&str> = super::mentioned(&subjects)
            .iter()
            .map(|subject| subject.id.as_str())
            .collect();
        assert_eq!(listed, ["c", "b"]);
    }

    #[test]
    fn reviews_with_no_claim_are_said_only_when_there_are_some() {
        use super::claimless_line;

        assert_eq!(claimless_line(0), None);
        assert_eq!(
            claimless_line(1_500).as_deref(),
            Some("no claim     1,500 reviews the splitter found no point in at all")
        );
    }

    #[test]
    fn the_training_export_says_each_kind_of_held_back_row_only_when_there_is_one() {
        use steamgauge_core::claimset::ExportReport;

        let said = |report: &ExportReport| {
            let mut out = Vec::new();
            super::say_training_export(&mut out, report, std::path::Path::new("t.jsonl")).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(
            said(&ExportReport::default()),
            "0 labelled claims -> t.jsonl\n"
        );

        let everything = said(&ExportReport {
            written: 1_234,
            no_claim: 2,
            measured_on: 6,
            measured_on_games: [7, 8].into(),
            recut: 4,
            other_words: 5,
            twice: 3,
        });
        let lines: Vec<&str> = everything.lines().collect();
        assert_eq!(lines.len(), 6, "{everything}");
        for (line, start) in lines.iter().zip([
            "1,234 labelled claims -> t.jsonl",
            "2 rows held back for carrying no claim",
            "3 claims two draws both handed out",
            "4 rows held back for naming bytes this build cuts no claim at",
            "5 rows held back because the kept review does not hold their words",
            "6 teaching rows held back for sitting on 7, 8,",
        ]) {
            assert!(line.starts_with(start), "{line}");
        }
    }

    #[test]
    fn a_draw_says_the_languages_it_was_limited_to_only_when_it_was() {
        use steamgauge_core::gold::GoldDraw;

        let said = |found: &GoldDraw| {
            let mut out = Vec::new();
            super::say_what_was_drawn(&mut out, found, "second").unwrap();
            String::from_utf8(out).unwrap()
        };
        let plain = said(&GoldDraw::default());
        assert!(
            plain.starts_with("games      0 held out\nblind      0 claims"),
            "{plain}"
        );
        assert!(!plain.contains("languages"), "{plain}");

        let limited = said(&GoldDraw {
            languages: vec!["english".to_owned(), "french".to_owned()],
            ..GoldDraw::default()
        });
        assert!(
            limited.contains(
                "languages  english and french only, so every figure from this is about \
                 english and french rather than the corpus\n"
            ),
            "{limited}"
        );

        assert!(!plain.contains("aimed at"), "{plain}");
        let aimed = said(&GoldDraw {
            boundaries: vec![("a".to_owned(), "b".to_owned())],
            elsewhere: 1_500,
            ..GoldDraw::default()
        });
        assert!(
            aimed.contains(
                "aimed at   a/b, leaving 1,500 disagreements on other boundaries unasked\n"
            ),
            "{aimed}"
        );
    }

    #[test]
    fn a_revisit_asks_about_the_words_subjects_and_games_it_was_given() {
        let question =
            super::revisit_question(&["door".to_owned()], &["bugs".to_owned()], &[5, 27]);
        assert_eq!(question.words, ["door"]);
        assert_eq!(question.subjects, ["bugs"]);
        assert_eq!(question.apps, [5, 27]);
    }

    #[test]
    fn cleared_sets_are_said_only_when_there_are_some() {
        assert_eq!(super::cleared_line(0), None);
        assert_eq!(
            super::cleared_line(2_000).as_deref(),
            Some("cleared    2,000 sets this draw no longer asks about")
        );
    }

    #[test]
    fn answers_land_in_a_file_named_for_the_kind_and_the_person() {
        use std::path::Path;

        assert_eq!(
            super::answers_file(false, "ada"),
            Path::new("gold-answers-ada.json")
        );
        assert_eq!(
            super::answers_file(true, "ada"),
            Path::new("gold-acceptable-ada.json")
        );
    }

    #[test]
    fn a_person_is_named_as_a_handle_is_written() {
        use super::a_person;

        assert_eq!(a_person("ada-1"), Ok("ada-1".to_owned()));
        let refused = a_person("Ada Lovelace").unwrap_err();
        assert!(
            refused.contains("cannot name a person's answers"),
            "{refused}"
        );
    }

    #[test]
    fn a_share_of_the_card_is_above_nothing_and_at_most_all_of_it() {
        use super::card_share;

        assert_eq!(card_share("0.5"), Ok(0.5));
        assert_eq!(card_share("1"), Ok(1.0));
        for refused in ["0", "-1", "1.5"] {
            let why = card_share(refused).unwrap_err();
            assert!(why.contains("is not a share of the card's time"), "{why}");
        }
        assert!(card_share("half").unwrap_err().contains("is not a number"));
    }

    #[test]
    fn a_boundary_is_two_different_subjects_of_the_sheet() {
        use super::a_boundary;

        assert_eq!(
            a_boundary("bugs/graphics"),
            Ok(("bugs".to_owned(), "graphics".to_owned()))
        );
        assert!(
            a_boundary("bugs")
                .unwrap_err()
                .contains("separated by a slash")
        );
        assert!(
            a_boundary("bugs/nosuch")
                .unwrap_err()
                .contains("nosuch is not a subject on the sheet")
        );
        assert!(
            a_boundary("bugs/bugs")
                .unwrap_err()
                .contains("bugs is not a boundary with itself")
        );
    }

    #[test]
    fn the_command_list_is_set_in_columns_with_each_command_in_its_own_group() {
        let mut command = command();
        let help = command.render_help().to_string();
        let (everyday, measuring) = help
            .split_once(&format!("{MEASURING_HEADING}:"))
            .expect("the measuring commands have their heading");
        for name in MEASURING {
            assert!(!everyday.contains(&format!("\n  {name} ")), "{name}");
        }
        for name in ["crawl", "read", "report", "connect", "help"] {
            assert!(!measuring.contains(&format!("\n  {name} ")), "{name}");
        }
        // The longest name is followed by two spaces and then its description.
        let longest = command
            .get_subcommands()
            .map(clap::Command::get_name)
            .chain(["help"])
            .max_by_key(|name| name.len())
            .unwrap();
        let after = help
            .split_once(&format!("\n  {longest}  "))
            .unwrap_or_else(|| panic!("{longest} is not followed by two spaces\n{help}"))
            .1;
        assert!(
            !after.starts_with(' '),
            "{longest} is followed by more than two spaces"
        );
    }

    /// An empty origin would send every request nowhere, so it names no stand-in.
    #[test]
    fn an_empty_stand_in_names_nothing() {
        let origin = "http://127.0.0.1:9".to_owned();
        assert_eq!(stand_in_named(Some(origin.clone())), Some(origin));
        assert_eq!(stand_in_named(None), None);
        assert_eq!(stand_in_named(Some(String::new())), None);
    }

    /// A crawl of a million reviews runs for hours, and a figure in seconds is arithmetic
    /// the reader has to do before the number means anything.
    #[test]
    fn a_run_reports_its_length_the_way_a_person_would_say_it() {
        use std::time::Duration;

        assert_eq!(elapsed(Duration::from_millis(1_500)), "1.5s");
        assert_eq!(elapsed(Duration::from_secs(59)), "59.0s");
        assert_eq!(elapsed(Duration::from_secs(60)), "1m 00s");
        assert_eq!(elapsed(Duration::from_secs(1_147)), "19m 07s");
        assert_eq!(elapsed(Duration::from_secs(3_600)), "1h 00m 00s");
        assert_eq!(elapsed(Duration::from_secs(11_455)), "3h 10m 55s");
    }

    #[test]
    fn help_lists_the_measuring_commands_apart_and_no_command_is_needed() {
        let mut command = command();
        let help = command.render_help().to_string();
        assert!(help.contains("Usage: steamgauge [COMMAND]"), "{help}");
        let (everyday, measuring) = help
            .split_once(&format!("{MEASURING_HEADING}:"))
            .expect("the measuring commands have their heading");
        for name in MEASURING {
            assert!(command.find_subcommand(name).is_some(), "{name}");
            assert!(measuring.contains(&format!("\n  {name} ")), "{name}");
        }
        for name in ["crawl", "read", "report", "connect", "help"] {
            assert!(everyday.contains(&format!("\n  {name} ")), "{name}");
        }
    }

    #[test]
    fn the_flag_default_is_the_encoder_the_library_would_have_picked() {
        // Two defaults that must agree: what `--model` falls back to, and what a corpus is
        // embedded with when nothing says otherwise. Drift between them would leave a corpus
        // holding vectors from an encoder nothing else expects, which is refused much later.
        let parsed = Cli::parse_from(["steamgauge", "embed", "1"]);
        let Some(Command::Embed { model, .. }) = parsed.command else {
            panic!("embed did not parse as embed");
        };
        assert_eq!(
            steamgauge_core::Encoder::from(model),
            steamgauge_core::Encoder::default()
        );
        assert_eq!(
            steamgauge_core::Encoder::from(Model::default()),
            model.into()
        );
    }

    #[test]
    fn a_removed_games_folder_is_no_captured_game() {
        let dir = std::env::temp_dir().join(format!("steamgauge-captured-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("appid=7/snapshot=5")).unwrap();
        std::fs::write(dir.join("appid=7/snapshot=5/shard-0000.parquet"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("appid=8")).unwrap();
        std::fs::write(dir.join("appid=8/writing.lock"), b"").unwrap();

        assert_eq!(super::captured_games(&dir), [7]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_teaching_draw_cuts_the_kept_copy_in_the_games_folder() {
        let root = std::env::temp_dir().join(format!("steamgauge-teach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let out = root.join("capture");
        let to = root.join("sets");
        let mut writer = steamgauge_core::capture::CaptureWriter::create(
            &out.join("appid=1/snapshot=1700000000/shard-0000.parquet"),
            1,
        )
        .unwrap();
        let review = serde_json::json!({
            "recommendationid": "1",
            "review": "The story is damn good fun. The music is far too loud.",
            "language": "english", "voted_up": true, "weighted_vote_score": "0.5",
            "votes_up": 3, "timestamp_created": 1_700_000_000,
            "author": {"steamid": "76561", "playtime_at_review": 3_000},
        });
        writer.write(&[&review]).unwrap();
        writer.close().unwrap();
        steamgauge_core::claimset::keep_reviews(
            &to.join("1"),
            [steamgauge_core::claimset::KeptReview {
                review_id: "1".to_owned(),
                language: "english".to_owned(),
                text: "The story is \u{2665}\u{2665}\u{2665}\u{2665} good fun. The music is far too loud."
                    .to_owned(),
            }],
        )
        .unwrap();

        super::run_sample_claims(
            &[1],
            &out,
            &super::Draw {
                reviews: 5,
                batch_size: 40,
                seed: 1,
                english: 1.0,
                to: &to,
                subset: "keyword",
            },
        )
        .unwrap();

        let sample: serde_json::Value =
            serde_json::from_slice(&std::fs::read(to.join("1/keyword/sample.json")).unwrap())
                .unwrap();
        let at: Vec<(u64, u64)> = sample[0]["claims"]
            .as_array()
            .unwrap()
            .iter()
            .map(|claim| {
                (
                    claim["start"].as_u64().unwrap(),
                    claim["end"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(at, [(0, 35), (36, 62)]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_set_is_asked_of_every_game_where_it_is_labelled() {
        let dir = std::env::temp_dir().join(format!("steamgauge-sets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // 7 was drawn only to teach, 8 has a random draw alone, 9 has both.
        for set in ["7/keyword", "8", "9", "9/keyword"] {
            std::fs::create_dir_all(dir.join(set)).unwrap();
            std::fs::write(dir.join(set).join("labels.json"), b"[]").unwrap();
        }

        assert_eq!(super::labelled_with(&dir, Some("keyword")).unwrap(), [7, 9]);
        assert_eq!(super::labelled_with(&dir, None).unwrap(), [8, 9]);

        // Only 9's random draw has a second reading.
        std::fs::create_dir_all(dir.join("9/second")).unwrap();
        std::fs::write(dir.join("9/second/labels.json"), b"[]").unwrap();
        assert_eq!(super::read_twice(&[], &dir, "second").unwrap(), [9]);
        assert_eq!(super::read_twice(&[8], &dir, "second").unwrap(), [8]);
        let none = super::read_twice(&[], &dir, "third").unwrap_err();
        assert!(none.to_string().contains("has a `third` labelling yet"));

        // A teaching set no game holds is refused before anything is drawn.
        let refused = super::run_second_opinion(&[], &dir, 1.0, 20, 1, Some("declined"), "second");
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .starts_with("no labelled sets under")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn answers_that_cannot_be_rewritten_whole_are_left_as_they_were() {
        let dir = std::env::temp_dir().join(format!("steamgauge-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("gold-answers.json");
        let before =
            r#"[{"app_id":7,"review_id":"r1","index":0},{"app_id":7,"review_id":"r2","index":0}]"#;
        std::fs::write(&from, before).unwrap();
        std::fs::create_dir(steamgauge_core::whole_file::beside(&from)).unwrap();

        assert!(super::drop_answers(&from, &[(7, "r1".to_owned(), 0)]).is_err());
        assert_eq!(std::fs::read_to_string(&from).unwrap(), before);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A person watching a download reads megabytes to the nearest one, with thousands marked.
    #[test]
    fn a_reader_download_line_gives_whole_megabytes_out_of_the_total() {
        use super::reader_progress_line;

        assert_eq!(
            reader_progress_line("model.onnx", 1_499_999, Some(1_118_206_465)),
            "  model.onnx          1 / 1,118 MB"
        );
        assert_eq!(
            reader_progress_line("model.onnx", 1_500_000, Some(235_277_157)),
            "  model.onnx          2 / 235 MB"
        );
        assert_eq!(
            reader_progress_line("reader.json", 2_068, None),
            "  reader.json         0 MB"
        );
        assert_eq!(
            reader_progress_line("model.onnx", 1_234_000_000, None),
            "  model.onnx      1,234 MB"
        );
    }

    /// A folder that cannot be made fails the fetch before any request, so nothing reaches the
    /// network and the failure is the caller's to see.
    #[tokio::test]
    async fn a_reader_that_cannot_be_put_in_place_fails_the_fetch() {
        let dir = steamgauge_stand_ins::tempdir::Dir::new();
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"").unwrap();
        let size = steamgauge_core::reader::Size::named("small").unwrap();

        let fetched = super::fetch_reader(size, &file.join("reader")).await;

        let said = fetched.unwrap_err().to_string();
        assert!(!said.contains("none has been published yet"), "{said}");
    }

    /// A size whose release is not pinned is never fetched, and the failure says why.
    #[tokio::test]
    async fn a_reader_with_no_pinned_release_is_not_fetched() {
        let dir = steamgauge_stand_ins::tempdir::Dir::new();
        let mut size = *steamgauge_core::reader::Size::named("small").unwrap();
        size.published.revision = "";

        let fetched = super::fetch_reader(&size, &dir.path().join("reader")).await;

        let said = fetched.unwrap_err().to_string();
        assert!(said.contains("none has been published yet"), "{said}");
    }

    /// A line is said only when something was cut away.
    #[test]
    fn labels_on_spans_no_longer_cut_are_said_only_when_there_are_some() {
        let said = |recut| {
            let mut out = Vec::new();
            super::print_recut(&mut out, recut).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(said(0), "");
        assert!(
            said(1).starts_with("recut      1 labels name bytes this build cuts no claim at"),
            "{}",
            said(1)
        );
        assert!(said(12_345).starts_with("recut      12,345 labels"));
    }

    /// A subject with nothing drawn has no margin to show.
    #[test]
    fn the_margins_of_a_neighbour_draw_are_shown_for_each_subject_that_has_any() {
        let by_subject = std::collections::BTreeMap::from([
            ("audio", (0_usize, f32::NEG_INFINITY, f32::INFINITY)),
            ("modding", (1_234_usize, 0.5, -0.125)),
        ]);
        let mut out = Vec::new();
        super::say_margins(&mut out, &by_subject, std::path::Path::new("sets")).unwrap();
        let said = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = said.lines().collect();

        assert!(
            lines.contains(&"  subject           drawn   widest  narrowest"),
            "{said}"
        );
        assert!(lines.contains(&"  audio                 0"), "{said}");
        assert!(
            lines.contains(&"  modding           1,234   +0.500     -0.125"),
            "{said}"
        );
        assert!(said.contains("--to sets/<app id>/retrieved"), "{said}");
    }

    /// A game that was never crawled has nothing to embed or draw from, and the command says so
    /// before it reaches for a model, which on a first run is a download.
    #[tokio::test]
    async fn a_game_with_no_capture_fails_before_any_model_is_fetched() {
        use steamgauge_core::{Encoder, model::Precision, taxonomy::Unit};

        let dir = steamgauge_stand_ins::tempdir::Dir::new();
        let (encoder, precision) = (Encoder::default(), Precision::default());
        // A model folder no program can make, so a build that reached for the model first fails
        // on the folder before it could ask anybody for a file.
        let plain = dir.path().join("plain");
        std::fs::write(&plain, b"").unwrap();
        let models = plain.join("models");
        let no_capture = |result: anyhow::Result<()>| {
            matches!(
                result.unwrap_err().downcast_ref::<steamgauge_core::Error>(),
                Some(steamgauge_core::Error::NoCapture { .. })
            )
        };

        let embedded = super::run_embed(
            5,
            dir.path(),
            8,
            Some(models.clone()),
            encoder,
            precision,
            Unit::Claim,
        )
        .await;
        assert!(no_capture(embedded));

        let drawn = super::run_rare_claims_by_neighbour(
            &[5],
            dir.path(),
            10,
            10,
            dir.path(),
            super::NeighbourDraw {
                model_dir: Some(models),
                encoder,
                precision,
                embed_batch: 8,
                only: Vec::new(),
            },
        )
        .await;
        assert!(no_capture(drawn));

        assert!(no_capture(super::run_distinct(5, dir.path(), 3, 1, None)));
    }

    #[test]
    fn answers_are_checked_against_this_builds_sheet() {
        let sheet = steamgauge_core::taxonomy::sheet();
        let check = |stamps: Vec<Option<&str>>| {
            let mut out = Vec::new();
            let outcome = super::answered_this_sheet(&mut out, stamps.into_iter());
            (outcome, String::from_utf8(out).unwrap())
        };
        let (outcome, said) = check(vec![Some(&sheet), Some(&sheet)]);
        outcome.unwrap();
        assert_eq!(said, "");

        let (outcome, said) = check(vec![None, Some(&sheet)]);
        outcome.unwrap();
        assert!(said.starts_with("unstamped  1 answers predate"), "{said}");
        let (_, said) = check(vec![None, None, None]);
        assert!(said.starts_with("unstamped  3 answers"), "{said}");

        let (outcome, said) = check(vec![Some("old"), None, Some(&sheet), Some("older")]);
        let refused = outcome.unwrap_err().to_string();
        assert!(
            refused.starts_with("2 of these answers were given against sheet `older`"),
            "{refused}"
        );
        assert_eq!(said, "");
    }

    #[test]
    fn an_adjudication_says_what_it_refused_for_each_kind_there_was() {
        let said = |counts: [u64; 3]| {
            let mut out = Vec::new();
            super::say_refused(&mut out, 7, counts).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(said([0, 0, 0]), "");
        assert_eq!(
            said([1, 0, 0]),
            "        7  1 answers name a claim this set does not have\n"
        );
        assert_eq!(
            said([0, 2, 0]),
            "        7  2 answers are on a template option its author left blank, refused\n"
        );
        assert_eq!(
            said([0, 0, 3]),
            "        7  3 answers name a span this build does not cut a claim at, refused\n"
        );
    }

    #[test]
    fn a_served_page_says_how_many_answers_it_picks_up_from_only_when_there_are_some() {
        assert_eq!(super::answers_held_line(0), None);
        assert_eq!(
            super::answers_held_line(1_234).as_deref(),
            Some("answers    1,234 already on disk, and the page picks up where they end")
        );
    }

    /// The fields of the first line of `said` that starts with `first`.
    fn fields_of_line<'a>(said: &'a str, first: &str) -> Option<Vec<&'a str>> {
        said.lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|fields| fields.first() == Some(&first))
    }

    #[test]
    fn a_draw_says_what_it_held_back_only_when_it_held_something_back() {
        use steamgauge_core::gold::GoldDraw;

        let said = |found: &GoldDraw| {
            let mut out = Vec::new();
            super::say_what_was_drawn(&mut out, found, "second").unwrap();
            String::from_utf8(out).unwrap()
        };
        let none = said(&GoldDraw::default());
        assert!(!none.contains("held back"), "{none}");
        assert!(!none.contains("mistagged"), "{none}");

        let some = said(&GoldDraw {
            declined: 3,
            mistagged: 2,
            ..GoldDraw::default()
        });
        let held = fields_of_line(&some, "held").unwrap();
        assert_eq!(held[..4], ["held", "back", "3", "template"], "{some}");
        let mistagged = fields_of_line(&some, "mistagged").unwrap();
        assert_eq!(
            mistagged[..4],
            ["mistagged", "2", "claims", "are"],
            "{some}"
        );
    }

    #[test]
    fn the_languages_of_a_handout_are_ranked_by_how_many_reviews_each_has() {
        use steamgauge_core::diverse::Handout;

        let review = |language: &str| Handout {
            review_id: String::new(),
            language: language.to_owned(),
            novelty: 0.0,
            review: String::new(),
        };
        let drawn: Vec<Handout> = [
            "french", "english", "german", "english", "german", "english",
        ]
        .into_iter()
        .map(review)
        .collect();
        assert_eq!(
            super::languages_ranked(&drawn),
            [("english", 3), ("german", 2), ("french", 1)]
        );
        let tied: Vec<Handout> = ["german", "french"].into_iter().map(review).collect();
        assert_eq!(
            super::languages_ranked(&tied),
            [("french", 1), ("german", 1)]
        );
        assert_eq!(super::languages_ranked(&[]).len(), 0);
    }

    fn pooled_said(games: &[steamgauge_core::measure::ClaimAgreement]) -> String {
        let mut out = Vec::new();
        super::print_pooled(&mut out, games).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_pooled_score_gives_no_share_answered_over_no_labelled_claims() {
        let nothing = steamgauge_core::measure::pooled(&[]);
        let said = pooled_said(&[nothing.clone(), nothing]);
        assert!(
            said.contains("pooled over 2 games: 0 labelled claims, 0 answered (-),"),
            "{said}"
        );
    }

    #[test]
    fn the_subjects_beyond_the_first_are_pooled_only_where_the_labels_or_the_reader_name_some() {
        use steamgauge_core::measure::Beyond;

        let game = |labelled, read, agreed| {
            let mut game = steamgauge_core::measure::pooled(&[]);
            game.beyond_the_first = Beyond {
                labelled,
                read,
                agreed,
            };
            game
        };
        assert!(!pooled_said(&[game(0, 0, 0)]).contains("beyond"));
        assert!(pooled_said(&[game(2, 0, 0)]).contains("labels give 2, the reader names 0"));
        assert!(pooled_said(&[game(0, 3, 0)]).contains("labels give 0, the reader names 3"));
        assert!(pooled_said(&[game(2, 3, 1)]).contains(
            "labels give 2, the reader names 3, 1 agree (precision 33.3%, recall 50.0%)"
        ));
    }

    #[test]
    fn only_a_person_adjudicated_set_may_be_called_accuracy() {
        let said = |labels: Option<&str>| {
            let mut out = Vec::new();
            super::print_what_these_figures_are(&mut out, labels).unwrap();
            String::from_utf8(out).unwrap()
        };
        let gold = format!("{}/one", steamgauge_core::gold::GOLD);
        assert!(said(Some(&gold)).contains("ACCURACY figures"));
        for labels in [None, Some("second"), Some("other/one")] {
            let figures = said(labels);
            assert!(figures.contains("AGREEMENT figures"), "{labels:?}");
            assert!(!figures.contains("ACCURACY"), "{labels:?}");
        }
    }

    #[test]
    fn an_encoder_download_is_announced_once_for_each_file() {
        let mut announced = String::new();
        assert!(super::is_new_file(&mut announced, "model.onnx"));
        assert_eq!(announced, "model.onnx");
        assert!(!super::is_new_file(&mut announced, "model.onnx"));
        assert!(super::is_new_file(&mut announced, "tokenizer.json"));
        assert_eq!(announced, "tokenizer.json");
    }

    #[test]
    fn a_progress_line_is_ended_only_where_a_terminal_was_shown_a_download() {
        assert!(super::leaves_a_line_open(true, "model.onnx"));
        assert!(!super::leaves_a_line_open(true, ""));
        assert!(!super::leaves_a_line_open(false, "model.onnx"));
        assert!(!super::leaves_a_line_open(false, ""));
    }

    #[test]
    fn a_log_gets_a_line_for_each_five_thousand_texts() {
        let mut last = 0;
        assert!(!super::worth_a_text_line(4_999, &mut last));
        assert_eq!(last, 0);
        assert!(super::worth_a_text_line(5_000, &mut last));
        assert_eq!(last, 5_000);
        assert!(!super::worth_a_text_line(9_999, &mut last));
        assert_eq!(last, 5_000);
        assert!(super::worth_a_text_line(16_000, &mut last));
        assert_eq!(last, 16_000);
    }

    #[test]
    fn a_neighbour_draw_is_limited_to_the_subjects_named_if_any_are() {
        assert_eq!(super::only_of(&[]), None);
        let named = ["vr".to_owned()];
        assert_eq!(super::only_of(&named), Some(&named[..]));
    }

    #[test]
    fn the_margins_of_each_game_are_added_to_the_totals_where_it_drew_something() {
        let mut totals = std::collections::BTreeMap::new();
        super::add_margins(&mut totals, &[("vr", 2, 0.5, 0.25), ("mods", 0, 0.0, 0.0)]);
        super::add_margins(&mut totals, &[("vr", 3, 0.75, -0.5), ("mods", 0, 0.0, 0.0)]);
        super::add_margins(&mut totals, &[("vr", 1, 0.5, 0.0)]);
        assert_eq!(totals["vr"], (6, 0.75, -0.5));
        assert_eq!(totals["mods"], (0, f32::NEG_INFINITY, f32::INFINITY));
    }

    #[test]
    fn a_neighbour_draw_totals_its_games_and_fails_when_none_drew_a_claim() {
        use steamgauge_core::claimset::DrawReport;

        let report = |reviews, claims, batches| DrawReport {
            reviews,
            claims,
            batches,
        };
        let said = |reports: &[DrawReport]| {
            let mut out = Vec::new();
            let outcome = super::say_drawn(&mut out, reports);
            (outcome, String::from_utf8(out).unwrap())
        };
        let (outcome, line) = said(&[report(2, 5, 1), report(3, 7, 2)]);
        outcome.unwrap();
        assert_eq!(line, "\ndrawn         5 reviews    12 claims   3 batches\n");
        for none in [&[][..], &[report(2, 0, 1)]] {
            let (outcome, line) = said(none);
            assert!(outcome.unwrap_err().to_string().contains("nothing drawn"));
            assert_eq!(line, "");
        }
    }

    #[test]
    fn a_crawl_report_warns_of_what_did_not_finish_and_says_nothing_of_what_did() {
        use steamgauge_core::crawl::CrawlReport;

        let said = |restarted, short, complete| {
            let report = CrawlReport {
                app_id: 5,
                name: String::new(),
                shards: 4,
                pages: 9,
                unique: 100,
                duplicates_this_run: 0,
                valve_total: 100,
                valve_positive: 90,
                valve_negative: 10,
                review_score_desc: "Mixed".to_owned(),
                elapsed: std::time::Duration::from_secs(3),
                dir: "capture".into(),
                complete,
                resumed: false,
                shards_restarted: restarted,
                shards_short: short,
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            super::print_report(&mut out, &mut err, &report).unwrap();
            (
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        };
        let (out, err) = said(0, 0, true);
        assert!(!out.contains("restarted"), "{out}");
        assert_eq!(err, "");

        let (out, err) = said(2, 0, true);
        assert!(
            fields_of_line(&out, "restarted")
                .unwrap()
                .starts_with(&["restarted", "2", "(steam"]),
            "{out}"
        );
        assert_eq!(err, "");

        let (_, err) = said(0, 3, false);
        assert!(err.contains("warning: 3 window(s) stayed short"), "{err}");
        assert!(!err.contains("some shards did not finish"), "{err}");

        let (_, err) = said(0, 0, false);
        assert!(err.contains("warning: some shards did not finish"), "{err}");
    }

    mod gold {
        use std::path::{Path, PathBuf};

        use serde_json::{Value, json};

        use super::super::{labels_on_file, run_ingest_gold};

        struct Scratch(PathBuf);

        impl Scratch {
            fn new(name: &str) -> Self {
                let path = std::env::temp_dir()
                    .join(format!("steamgauge-gold-{name}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&path);
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn a_missing_labels_file_holds_no_labels_and_an_unreadable_one_is_an_error() {
            let scratch = Scratch::new("labels-file");
            let path = scratch.0.join("labels.json");
            assert_eq!(labels_on_file(&path).unwrap().len(), 0);
            std::fs::create_dir(&path).unwrap();
            labels_on_file(&path).unwrap_err();
        }

        /// The review the set is drawn from, which this build cuts into two claims.
        const REVIEW: &str = "The game runs badly on my laptop. It is worth the full price.";

        /// A set of one review with two claims, labelled by a model, and the review's kept text.
        fn a_set(reference: &Path) -> PathBuf {
            let set = reference.join("7");
            steamgauge_core::claimset::keep_reviews(
                &set,
                [steamgauge_core::claimset::KeptReview {
                    review_id: "r1".to_owned(),
                    language: "russian".to_owned(),
                    text: REVIEW.to_owned(),
                }],
            )
            .unwrap();
            let sample = json!([{
                "id": "r1", "app_id": 7, "language": "russian", "subset": "random",
                "claims": [
                    {"index": 0, "start": 0, "end": 33,
                     "text": "The game runs badly on my laptop."},
                    {"index": 1, "start": 34, "end": 61, "text": "It is worth the full price."}
                ]
            }]);
            std::fs::write(set.join("sample.json"), sample.to_string()).unwrap();
            let label = |index: u16, start: u32, end: u32| {
                json!({
                    "review_id": "r1", "index": index, "app_id": 7,
                    "language": "russian", "subset": "random", "start": start, "end": end,
                    "taxonomy": "a-sheet", "produced_by": "a-model",
                    "subject": "performance", "polarity": "complaint", "ironic": false,
                    "confidence": "high", "ambiguous": false, "split_wrong": false
                })
            };
            std::fs::write(
                set.join("labels.json"),
                json!([label(0, 0, 33), label(1, 34, 61)]).to_string(),
            )
            .unwrap();
            set
        }

        fn answer(index: u16, subject: &str, by: &str) -> Value {
            json!({
                "app_id": 7, "review_id": "r1", "index": index,
                "subject": subject, "polarity": "complaint",
                "sheet": steamgauge_core::taxonomy::sheet(), "by": by
            })
        }

        fn ingest(scratch: &Scratch, name: &str, answers: &[Value]) -> anyhow::Result<()> {
            let file = scratch.0.join(name);
            std::fs::write(&file, serde_json::to_vec(answers)?)?;
            run_ingest_gold(&file, &scratch.0.join("reference"))
        }

        #[test]
        fn an_answer_is_filed_only_where_the_kept_text_says_its_span_is_still_a_claim() {
            let scratch = Scratch::new("kept");
            let set = a_set(&scratch.0.join("reference"));
            let kept = set.join(steamgauge_core::claimset::REVIEWS);
            let held_text = std::fs::read(&kept).unwrap();
            std::fs::remove_file(&kept).unwrap();
            let file = scratch.0.join("answers.json");
            std::fs::write(&file, json!([answer(0, "story", "one")]).to_string()).unwrap();
            assert!(
                run_ingest_gold(&file, &scratch.0.join("reference")).is_err(),
                "without the review's text nothing says the answer is about a claim this build cuts"
            );
            std::fs::write(&kept, held_text).unwrap();

            // An older splitter kept the review whole. This build cuts it in two, so an answer
            // about the whole review is about no claim the reader is handed.
            let labels = json!([{
                "review_id": "r1", "index": 0, "app_id": 7, "language": "russian",
                "subset": "random", "start": 0, "end": 61, "taxonomy": "a-sheet",
                "produced_by": "a-model", "subject": "performance", "polarity": "complaint",
                "ironic": false, "confidence": "high", "ambiguous": false, "split_wrong": false
            }]);
            std::fs::write(set.join("labels.json"), labels.to_string()).unwrap();
            ingest(&scratch, "stale.json", &[answer(0, "story", "one")]).unwrap();
            assert!(
                held(&set, "one").is_empty(),
                "an answer on a span this build no longer cuts was filed"
            );
        }

        fn held(set: &Path, who: &str) -> Vec<(u16, String, String)> {
            let labels: Vec<Value> = serde_json::from_slice(
                &std::fs::read(steamgauge_core::gold::answers_of(set, who).join("labels.json"))
                    .unwrap(),
            )
            .unwrap();
            labels
                .iter()
                .map(|label| {
                    (
                        u16::try_from(label["index"].as_u64().unwrap()).unwrap(),
                        label["subject"].as_str().unwrap().to_owned(),
                        label["produced_by"].as_str().unwrap().to_owned(),
                    )
                })
                .collect()
        }

        #[test]
        fn a_persons_second_file_adds_to_their_first_and_an_answer_given_again_replaces_it() {
            let scratch = Scratch::new("merged");
            let set = a_set(&scratch.0.join("reference"));

            ingest(&scratch, "first.json", &[answer(0, "story", "one")]).unwrap();
            ingest(
                &scratch,
                "second.json",
                &[answer(1, "price", "one"), answer(0, "graphics", "one")],
            )
            .unwrap();

            assert_eq!(
                held(&set, "one"),
                [
                    (0, "graphics".to_owned(), "one".to_owned()),
                    (1, "price".to_owned(), "one".to_owned())
                ]
            );
        }

        #[test]
        fn a_later_answer_replaces_an_earlier_one_to_the_same_bytes_under_another_index() {
            let scratch = Scratch::new("renumbered");
            let set = a_set(&scratch.0.join("reference"));
            ingest(&scratch, "first.json", &[answer(0, "story", "one")]).unwrap();

            // The set is drawn again with its two claims numbered the other way round.
            let sample = json!([{
                "id": "r1", "app_id": 7, "language": "russian", "subset": "random",
                "claims": [
                    {"index": 0, "start": 34, "end": 61, "text": "It is worth the full price."},
                    {"index": 1, "start": 0, "end": 33,
                     "text": "The game runs badly on my laptop."}
                ]
            }]);
            std::fs::write(set.join("sample.json"), sample.to_string()).unwrap();
            let label = |index: u16, start: u32, end: u32| {
                json!({
                    "review_id": "r1", "index": index, "app_id": 7,
                    "language": "russian", "subset": "random", "start": start, "end": end,
                    "taxonomy": "a-sheet", "produced_by": "a-model",
                    "subject": "performance", "polarity": "complaint", "ironic": false,
                    "confidence": "high", "ambiguous": false, "split_wrong": false
                })
            };
            std::fs::write(
                set.join("labels.json"),
                json!([label(0, 34, 61), label(1, 0, 33)]).to_string(),
            )
            .unwrap();

            ingest(&scratch, "second.json", &[answer(1, "price", "one")]).unwrap();
            assert_eq!(
                held(&set, "one"),
                [(1, "price".to_owned(), "one".to_owned())]
            );
            ingest(&scratch, "third.json", &[answer(0, "story", "one")]).unwrap();
            assert_eq!(
                held(&set, "one"),
                [
                    (0, "story".to_owned(), "one".to_owned()),
                    (1, "price".to_owned(), "one".to_owned())
                ]
            );
        }

        #[test]
        fn two_people_answering_the_same_claim_are_both_kept() {
            let scratch = Scratch::new("two");
            let set = a_set(&scratch.0.join("reference"));

            ingest(&scratch, "one.json", &[answer(0, "story", "one")]).unwrap();
            ingest(&scratch, "two.json", &[answer(0, "price", "two")]).unwrap();

            assert_eq!(
                held(&set, "one"),
                [(0, "story".to_owned(), "one".to_owned())]
            );
            assert_eq!(
                held(&set, "two"),
                [(0, "price".to_owned(), "two".to_owned())]
            );
        }

        #[test]
        fn a_file_from_two_people_or_from_a_name_that_is_no_handle_is_refused() {
            let scratch = Scratch::new("refused");
            let set = a_set(&scratch.0.join("reference"));

            let mixed = ingest(
                &scratch,
                "mixed.json",
                &[answer(0, "story", "one"), answer(1, "price", "two")],
            )
            .unwrap_err();
            assert!(mixed.to_string().contains("one and two"), "{mixed}");
            assert!(ingest(&scratch, "climbs.json", &[answer(0, "story", "../one")]).is_err());
            assert!(ingest(&scratch, "empty.json", &[]).is_err());
            assert!(!set.join("gold").exists(), "nothing was filed");
        }

        #[test]
        fn an_acceptability_answer_given_against_another_sheet_is_refused_and_nothing_is_filed() {
            let scratch = Scratch::new("judged");
            let set = a_set(&scratch.0.join("reference"));
            let judged = json!({
                "app_id": 7, "review_id": "r1", "index": 0,
                "offered": "price", "acceptable": true,
                "sheet": "an-older-sheet", "by": "one"
            });
            let outcome = ingest(&scratch, "judged.json", &[judged]).map_err(|e| e.to_string());
            let filed = set.join("gold").exists();
            assert!(
                outcome
                    .as_ref()
                    .is_err_and(|error| error.contains("an-older-sheet"))
                    && !filed,
                "ingested as {outcome:?}, and something filed under gold: {filed}"
            );
        }
    }
}
