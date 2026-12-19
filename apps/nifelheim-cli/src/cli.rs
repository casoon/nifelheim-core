//! Command line definition (clap). No logic here.

use std::path::PathBuf;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};

const LONG_ABOUT: &str = r"nifelheim: local speech production.

Which command for which job:
  speak       One text to one WAV file. No project needed.
  audiobook   A book as an ONML manuscript with a casting file: render plan, render with
              quality check, release per segment, export (WAV master, MP3 chapters, M4B).
  production  The same book, worked on in stages: passes over several models or voices,
              progress per chapter and role, approval, exchange view, manuscript corrections.
  dialog      A script of roles, lines and pauses (Markdown), rendered line by line and mixed.
              For conversations and plays, not for continuous narration.
  video       Voice-over for a video: a script with time marks, retimed to fit, exported as MP4.

Around them: `cast` (who speaks which role), `voices` and `pronunciation` (library and
dictionary), `transcribe` (speech to text), `models` (install and verify), `serve` (local
gateway). Run `nifelheim doctor` to check the installation.";

#[derive(Debug, Parser)]
#[command(
    name = "nifelheim",
    version,
    about = "nifelheim: local speech production",
    long_about = LONG_ABOUT,
    after_help = "Exit codes: 0 ok, 1 failure, 2 usage, 3 invalid input, 4 resources (RAM, busy, \
                  blocked model), 5 data directory locked, 6 model missing or failed verification, \
                  7 job cancelled, 130 job paused by Ctrl-C"
)]
pub struct Cli {
    /// Data directory (database, model cache, projects).
    /// Default: ~/Library/Application Support/nifelheim
    #[arg(long, global = true, env = "NIFELHEIM_DATA_DIR", value_name = "DIR")]
    pub data_dir: Option<PathBuf>,

    /// Machine-readable output: one JSON document on stdout, errors as JSON on stderr.
    #[arg(long, global = true)]
    pub json: bool,

    /// Base URL for model downloads (testing).
    #[arg(long, global = true, env = "NIFELHEIM_MODEL_BASE_URL", hide = true)]
    pub model_base_url: Option<String>,

    /// Simulated time per generated segment of the mock engine in ms (testing).
    #[arg(
        long,
        global = true,
        env = "NIFELHEIM_MOCK_DELAY_MS",
        hide = true,
        default_value_t = 0
    )]
    pub mock_delay_ms: u64,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List, install, verify and remove models.
    #[command(subcommand)]
    Models(ModelsCommand),
    /// Render text to a WAV file.
    Speak(SpeakArgs),
    /// Inspect and control jobs.
    #[command(subcommand)]
    Jobs(JobsCommand),
    /// Live CPU, RAM, swap and worker RAM readings.
    Resources(ResourcesArgs),
    /// Validate ONML files, export the schema, export SSML.
    #[command(subcommand)]
    Onml(OnmlCommand),
    /// Terms of use: show the text, accept it (a person does this once), check the state. Voices
    /// and exports need the acceptance of the current text.
    #[command(subcommand)]
    Terms(TermsCommand),
    /// Voice library: import references, consent, transcripts, quality check, delete.
    #[command(subcommand)]
    Voices(VoicesCommand),
    /// Pronunciation dictionary (global and per project) for the normalized speech text.
    #[command(subcommand)]
    Pronunciation(PronunciationCommand),
    /// Casting of a project: who speaks which role, kept separate from the .onml.
    Cast(CastArgs),
    /// Audiobook production: render plan, render with quality check, release, export.
    #[command(subcommand)]
    Audiobook(AudiobookCommand),
    /// Partial production of a book: stable parts, passes over several models, production
    /// state, approval, exchange view, correction of the manuscript.
    #[command(subcommand)]
    Production(ProductionCommand),
    /// Dialog production: script of roles, lines and pauses, Markdown form, render, mix.
    #[command(subcommand)]
    Dialog(DialogCommand),
    /// Transcription studio: recognize, correct, export SRT/VTT, hand over to a timeline.
    #[command(subcommand)]
    Transcribe(TranscribeCommand),
    /// Voice conversion: re-voicing workflow, A/B pair. Direct conversion is not available.
    #[command(subcommand)]
    Convert(ConvertCommand),
    /// Video production: probe, script import, time budget, retiming, export, dubbing by script.
    #[command(subcommand)]
    Video(VideoCommand),
    /// Local gateway: REST on loopback with a token and/or an MCP server. The
    /// process holds the data directory; other `nifelheim` processes reach it through the gateway.
    Serve(ServeArgs),
    /// Reproducible benchmark suite over one or more models: RTF, load time, peak RAM, quality.
    Bench(BenchArgs),
    /// Signal checks on audio files (peak, clipping, silence, duration).
    #[command(subcommand)]
    Quality(QualityCommand),
    /// Check a book against the check profile: ONML rules before rendering, audio rules over the
    /// rendered chapters, optionally the text of every segment. Errors block the export.
    #[command(subcommand)]
    Check(CheckCommand),
    /// Check the installation: uv, Python, worker, ffmpeg, whisper-cli, platform, RAM, data
    /// directory, terms and models. Each check says ok, warn or fail and how to fix it; exit 1
    /// if any check fails.
    Doctor,
    /// Print a shell completion script to stdout.
    Completions(CompletionsArgs),
    /// Where the model worker project is found.
    #[command(subcommand)]
    Worker(WorkerCommand),
}

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Shell to generate the script for.
    #[arg(value_enum)]
    pub shell: clap_complete::Shell,
}

#[derive(Debug, Subcommand)]
pub enum WorkerCommand {
    /// Print the resolved worker directory and where it was found (environment variable,
    /// installation, data directory or source checkout). Exit 1 if there is none.
    Path,
}

#[derive(Debug, Subcommand)]
pub enum TermsCommand {
    /// Print the terms of use (a draft until it has been reviewed by a lawyer).
    Show(TermsLangArgs),
    /// Accept the current terms of use. Logged locally in `terms.jsonl` (version, SHA-256 of
    /// the text, time in UTC, program version, actor). Asks for confirmation unless --yes.
    Accept(TermsAcceptArgs),
    /// Whether the current version of the terms is accepted (exit 0 either way).
    Status,
}

#[derive(Debug, Args)]
pub struct TermsLangArgs {
    /// Language of the text.
    #[arg(long, default_value = "de", value_parser = ["de", "en"])]
    pub lang: String,
}

#[derive(Debug, Args)]
pub struct TermsAcceptArgs {
    #[command(flatten)]
    pub lang: TermsLangArgs,
    /// Accept without the prompt.
    #[arg(long)]
    pub yes: bool,
    /// Name that goes into the log as `human:<name>`.
    #[arg(long, value_name = "NAME", default_value = "cli")]
    pub by: String,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("transport").required(true).multiple(true).args(["rest", "mcp_stdio", "rotate_token"])))]
pub struct ServeArgs {
    /// Serve the REST API (and SSE) on a loopback address.
    #[arg(long)]
    pub rest: bool,
    /// Loopback address of the REST API (port 0 picks a free one).
    #[arg(long, default_value = "127.0.0.1:7878", value_name = "ADDR")]
    pub bind: String,
    /// Serve MCP on stdin/stdout. Nothing else is written to stdout then.
    #[arg(long)]
    pub mcp_stdio: bool,
    /// Also serve MCP over HTTP at /mcp of the REST address (same guard and token). Needs --rest.
    #[arg(long, requires = "rest")]
    pub mcp_http: bool,
    /// Token file (created with mode 0600 if missing). Default: gateway.token in the data directory.
    #[arg(long, value_name = "FILE")]
    pub token_file: Option<PathBuf>,
    /// Replace the token in the token file by a new one and exit (mode 0600). The old token is
    /// void for every server started afterwards; a running server keeps the token it read at
    /// start until it is restarted.
    #[arg(long, conflicts_with_all = ["rest", "mcp_stdio", "mcp_http"])]
    pub rotate_token: bool,
    /// Sustained requests per second the gateway accepts (REST and MCP over HTTP, health
    /// excepted); more get 429 with Retry-After. 0 turns the limit off.
    #[arg(
        long,
        env = "NIFELHEIM_RATE_LIMIT",
        default_value_t = 20,
        value_name = "N"
    )]
    pub rate_limit: u32,
    /// Requests accepted at once before the rate applies.
    #[arg(
        long,
        env = "NIFELHEIM_RATE_BURST",
        default_value_t = 40,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub rate_burst: u32,
    /// Directory requests may read from, besides the data directory (repeatable).
    #[arg(long = "allow-root", value_name = "DIR")]
    pub allow_roots: Vec<PathBuf>,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
    /// whisper.cpp model for `transcribe_audio` / `/v1/audio/transcriptions` (offline).
    #[arg(long, value_name = "FILE")]
    pub asr_model: Option<PathBuf>,
    /// whisper.cpp executable.
    #[arg(long, value_name = "FILE", default_value = "whisper-cli")]
    pub asr_binary: PathBuf,
    /// JSON object of file name to transcript instead of a recognizer (testing).
    #[arg(long, value_name = "FILE", hide = true)]
    pub asr_fake: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct BenchArgs {
    /// Print an example suite and exit.
    #[arg(long, conflicts_with = "suite")]
    pub example_suite: bool,
    /// Suite file (JSON).
    #[arg(long, value_name = "FILE", required_unless_present = "example_suite")]
    pub suite: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
    /// Write the JSON report to this file as well.
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum QualityCommand {
    /// Measure a WAV file. Exit 3 if a finding blocks (error severity); warnings are printed.
    Check {
        file: PathBuf,
        /// Characters of the spoken text, to judge the duration.
        #[arg(long, value_name = "N")]
        expected_chars: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GenreArg {
    /// One narrator reads (the default for a single narrator casting).
    Reading,
    /// An ensemble plays (the default for an ensemble casting).
    Drama,
}

/// Which profile a check uses.
#[derive(Debug, Args)]
pub struct CheckProfileOpts {
    /// Check profile overlay (JSON): replaces single values of the shipped profile, after the
    /// project's `check-profile.json`.
    #[arg(long, value_name = "FILE")]
    pub profile: Option<PathBuf>,
    /// Section of the profile; default: from the casting (reading for a single narrator).
    #[arg(long, value_enum)]
    pub genre: Option<GenreArg>,
}

#[derive(Debug, Args)]
pub struct CheckBookArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[command(flatten)]
    pub profile: CheckProfileOpts,
    /// Also compare every stored segment with its target text. Needs an installed whisper.cpp
    /// model (default lookup as for `--quality-check`); without one this part is reported as
    /// skipped, never as passed.
    #[arg(long)]
    pub asr: bool,
    /// Local whisper.cpp model file for the transcript comparison (implies `--asr`).
    #[arg(long, value_name = "FILE")]
    pub asr_model: Option<PathBuf>,
    /// whisper.cpp binary.
    #[arg(long, value_name = "FILE", default_value = "whisper-cli")]
    pub asr_binary: PathBuf,
    /// JSON object file name -> transcript text, answers the check instead of a model (testing).
    #[arg(long, value_name = "FILE", hide = true)]
    pub asr_fake: Option<PathBuf>,
    /// Target loudness in LUFS for rule B-03; default: the profile's.
    #[arg(long, value_name = "LUFS", allow_negative_numbers = true)]
    pub lufs: Option<f64>,
    /// True-peak ceiling in dBTP for rule B-03; default: the profile's.
    #[arg(long, value_name = "DBTP", allow_negative_numbers = true)]
    pub true_peak: Option<f64>,
    /// Allowed distance from the target in LU for rule B-03; default: the profile's.
    #[arg(long, value_name = "LU")]
    pub tolerance: Option<f64>,
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Args)]
pub struct CheckOnmlArgs {
    /// The ONML file. Read only.
    pub file: PathBuf,
    #[command(flatten)]
    pub profile: CheckProfileOpts,
}

#[derive(Debug, Args)]
pub struct CheckAudioArgs {
    /// A WAV file: one chapter, one voice. Judged as it is (no master gain).
    pub file: PathBuf,
    #[command(flatten)]
    pub profile: CheckProfileOpts,
}

#[derive(Debug, Args)]
pub struct CheckReleaseArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Finding to release, as printed: `<rule>@<scope>`, for example `A-01@chapter:c1`.
    #[arg(long, value_name = "KEY")]
    pub key: String,
    /// Why the finding is acceptable; kept in the project.
    #[arg(long, value_name = "TEXT")]
    pub reason: String,
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Subcommand)]
pub enum CheckCommand {
    /// Check a book of a project. Exit 3 if an error finding is not released.
    Book(CheckBookArgs),
    /// The ONML rules (O-01 to O-05) of a file; no project needed. Exit 3 on error findings.
    Onml(CheckOnmlArgs),
    /// The audio rules on one WAV file, as it is; no project needed. Exit 3 on error findings.
    Audio(CheckAudioArgs),
    /// Release one finding for the current state of the book. Only a person; any change to text,
    /// voice or montage voids it.
    Release(CheckReleaseArgs),
    /// The releases of a project, also outdated ones.
    Releases(BookProjectArgs),
}

/// Only the project.
#[derive(Debug, Args)]
pub struct BookProjectArgs {
    /// Project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VoiceKindArg {
    /// Cloned from reference recordings.
    Clone,
    /// Designed from a description.
    Design,
}

#[derive(Debug, Subcommand)]
pub enum VoicesCommand {
    /// List all voice profiles with their lock state.
    List,
    /// Import a WAV as reference. Creates a profile (--name) or adds a reference to an existing
    /// one (--voice). The file is analysed: quality warnings are printed, the import is kept.
    /// Without the confirmation (--confirm) the profile stays locked for production.
    Import(VoiceImportArgs),
    /// Import profile.json and its sibling reference.flac as a new locked voice.
    ImportProfile { profile: PathBuf },
    /// One profile with references, warnings, transcripts, consent and representations.
    Show { id: String },
    /// Show, set, import or clear the transcript of a reference.
    Transcript(VoiceTranscriptArgs),
    /// Show, give or withdraw the confirmation of the rights to a voice (--confirm).
    Consent(VoiceConsentArgs),
    /// Show or set the sound of a voice at assembly in every project: given values replace
    /// the stored ones, --clear removes all. A casting can override it per role.
    Sound {
        id: String,
        #[command(flatten)]
        sound: SoundArgs,
    },
    /// Delete a profile with all reference files and representations. Cannot be undone.
    Delete { id: String },
    /// Verify the reference files and analyse them again. Exit 0: usable (warnings possible),
    /// 3: locked for production or a reference file is missing or changed.
    Check { id: String },
    /// Voice design: create a profile from a description, generate three variants, choose one
    /// and save it as a reusable clone profile.
    #[command(subcommand)]
    Design(VoiceDesignCommand),
}

#[derive(Debug, Subcommand)]
pub enum VoiceDesignCommand {
    /// Create a design profile with three empty variant slots. It stays locked for production
    /// until the rights are confirmed (--confirm here, or `voices consent`).
    Create(VoiceDesignCreateArgs),
    /// Generate the free variant slots with a voice design model (one sample per slot).
    Generate(VoiceDesignGenerateArgs),
    /// Choose the variant (1 to 3) that is saved next.
    Choose {
        id: String,
        /// Variant slot, 1-based.
        slot: usize,
    },
    /// Save the chosen variant as a new clone profile; it takes over the consent of the design
    /// profile, so without a confirmation the new profile is locked too.
    Save {
        id: String,
        /// Name of the new clone profile.
        #[arg(long)]
        name: String,
    },
}

#[derive(Debug, Args)]
pub struct VoiceDesignCreateArgs {
    /// Display name of the profile.
    #[arg(long)]
    pub name: String,
    /// Description of the voice.
    #[arg(long)]
    pub description: String,
    /// Style preset: tutorial, sachbuch or erzaehlung.
    #[arg(long, default_value = "sachbuch", value_parser = ["tutorial", "sachbuch", "erzaehlung"])]
    pub preset: String,
    /// Structured style entry `key=value` (repeatable), e.g. `pace=slow`.
    #[arg(long, value_name = "KEY=VALUE")]
    pub style: Vec<String>,
    /// Confirm that you hold the rights to this voice or have the consent of the people
    /// concerned (the terms of use apply, see `nifelheim terms show`).
    #[arg(long)]
    pub confirm: bool,
    /// Optional note: whose voice it is and who agreed.
    #[arg(long)]
    pub subject: Option<String>,
    /// Optional note: where the voice description comes from.
    #[arg(long)]
    pub origin: Option<String>,
    /// Optional note: what authorizes the use.
    #[arg(long)]
    pub authorization: Option<String>,
}

#[derive(Debug, Args)]
pub struct VoiceDesignGenerateArgs {
    pub id: String,
    /// Catalog model id with voice design (see `nifelheim models list`).
    #[arg(long, value_name = "ID")]
    pub model: String,
    /// Sample text spoken for every free variant.
    #[arg(long)]
    pub text: String,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
}

#[derive(Debug, Args)]
pub struct VoiceImportArgs {
    /// Reference recording (WAV, PCM 16 bit or 32 bit float, mono or stereo).
    pub wav: PathBuf,
    /// Name of a new profile.
    #[arg(long, conflicts_with = "voice", required_unless_present = "voice")]
    pub name: Option<String>,
    /// Add the recording to this profile instead of creating one.
    #[arg(long, value_name = "ID")]
    pub voice: Option<String>,
    #[arg(long, value_enum, default_value = "clone", requires = "name")]
    pub kind: VoiceKindArg,
    /// Transcript of the recording.
    #[arg(long)]
    pub transcript: Option<String>,
    /// Confirm that you hold the rights to this voice or have the consent of the people
    /// concerned (the terms of use apply, see `nifelheim terms show`).
    #[arg(long)]
    pub confirm: bool,
    /// Optional note: whose voice it is and who agreed.
    #[arg(long)]
    pub subject: Option<String>,
    /// Optional note: where the recording comes from.
    #[arg(long)]
    pub origin: Option<String>,
    /// Optional note: what authorizes the use (licence, contract, own recording).
    #[arg(long)]
    pub authorization: Option<String>,
}

#[derive(Debug, Args)]
pub struct VoiceTranscriptArgs {
    pub id: String,
    /// Reference id; optional when the profile has exactly one.
    #[arg(long, value_name = "ID")]
    pub reference: Option<String>,
    /// New transcript text (corrects an earlier one).
    #[arg(conflicts_with_all = ["file", "clear"])]
    pub text: Option<String>,
    /// Import the transcript from a UTF-8 text file.
    #[arg(long, value_name = "FILE", conflicts_with = "clear")]
    pub file: Option<PathBuf>,
    /// Remove the transcript.
    #[arg(long)]
    pub clear: bool,
}

#[derive(Debug, Args)]
pub struct VoiceConsentArgs {
    pub id: String,
    /// Confirm that you hold the rights to this voice or have the consent of the people
    /// concerned (the terms of use apply, see `nifelheim terms show`).
    #[arg(long, conflicts_with = "revoke")]
    pub confirm: bool,
    /// Optional note: whose voice it is and who agreed.
    #[arg(long, conflicts_with = "revoke")]
    pub subject: Option<String>,
    /// Optional note: where the recording comes from.
    #[arg(long, conflicts_with = "revoke")]
    pub origin: Option<String>,
    /// Optional note: what authorizes the use.
    #[arg(long, conflicts_with = "revoke")]
    pub authorization: Option<String>,
    /// Withdraw the confirmation; the profile is locked for production again.
    #[arg(long)]
    pub revoke: bool,
}

#[derive(Debug, Args)]
pub struct DictionaryScopeArgs {
    /// Project id; without it the global dictionary is used.
    #[arg(long, value_name = "ID", global = true)]
    pub project: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum PronunciationCommand {
    /// List the rules (with --project: project rules and global rules) and static findings.
    List(DictionaryScopeArgs),
    /// Add a rule. Matches whole words and respects case unless told otherwise.
    Add {
        /// Text to find.
        search: String,
        /// Spoken form that replaces it.
        replacement: String,
        /// Higher priority wins an overlap.
        #[arg(long, default_value_t = 0, allow_negative_numbers = true)]
        priority: i32,
        /// Also match inside longer words.
        #[arg(long)]
        substring: bool,
        /// Ignore upper and lower case.
        #[arg(long)]
        ignore_case: bool,
        #[command(flatten)]
        scope: DictionaryScopeArgs,
    },
    /// Remove a rule by id.
    Remove {
        id: String,
        #[command(flatten)]
        scope: DictionaryScopeArgs,
    },
    /// Apply the rules to a text and print the result. Reads the argument, --text-file or
    /// stdin; nothing is written back, the source stays untouched. Overlaps are reported as
    /// findings on stderr (with --json in the document).
    Apply {
        text: Option<String>,
        #[arg(long, value_name = "FILE", conflicts_with = "text")]
        text_file: Option<PathBuf>,
        #[command(flatten)]
        scope: DictionaryScopeArgs,
    },
}

#[derive(Debug, Subcommand)]
pub enum OnmlCommand {
    /// Validate an ONML file. Exit 0: valid, 3: invalid (findings with code, line, column and
    /// element id; with --json as a document on stdout).
    Validate { file: PathBuf },
    /// Migrate a legacy NFML (`.nfml`, namespace `urn:nifelheim:nfml:1`) or OAML file (`.oaml`, namespace `urn:ordliva:oaml:1`) to ONML 1.0
    /// (`.onml`). The document must be valid; the content is carried over unchanged (comments
    /// are not part of the format and are dropped). Refuses to overwrite `--out`.
    Migrate {
        file: PathBuf,
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// Print the machine-readable schema (standard styles, value ranges, elements, error
    /// codes) as JSON.
    Schema,
    /// Export the SSML subset of a valid ONML file to stdout. The loss report goes to stderr
    /// (with --json: one document with `ssml` and `loss_report` on stdout).
    Ssml { file: PathBuf },
    /// Import a manuscript (TXT, Markdown, EPUB, HTML, DOCX, Typst `.typ`) into a baseline ONML document with a sidecar
    /// source map. Deterministic: one chapter per source chapter, one element per block, each
    /// with `src` set to its block id. No model, no network. A `.typ` file is only parsed
    /// unless --evaluate is given: code, includes and unknown functions are reported as findings
    /// (codes and offsets, never text), the function set `nifelheim` becomes direction in the
    /// draft, and a second sidecar maps the blocks to byte spans of the `.typ`.
    Import(OnmlImportArgs),
    /// Compare an ONML document with its source manuscript (text diff, VTEST-02). Exit 0:
    /// complete, 3: deleted, doubled, moved or invented passages (findings with codes and
    /// ranges; with --json as a document on stdout).
    Check(OnmlCheckArgs),
    /// Write the Typst package `nifelheim` (the ONML function set: `say`, `pause`, `em`, `role`,
    /// `style`, `direction`, `skip`, `pronounce`, `verse`) to `DIR/local/nifelheim/<version>/`,
    /// ready for `typst --package-path DIR` or, with DIR set to the Typst package folder, for
    /// `#import "@local/nifelheim:<version>": *`. The package is generated from the ONML schema;
    /// the importer does not need it installed. Refuses to overwrite an existing version.
    TypstPackage {
        /// Package folder (the one that contains `local/`); created if missing.
        #[arg(value_name = "DIR")]
        dir: PathBuf,
    },
    /// Character bible of a manuscript (pipeline step 3, manual and deterministic): figures,
    /// aliases, relations, evidence anchors, name suggestions. No model, no network.
    Figuren(FigurenArgs),
}

#[derive(Debug, Args)]
pub struct FigurenArgs {
    /// The manuscript the bible belongs to (imported again, so its extraction hash binds the
    /// bible).
    #[arg(long, value_name = "FILE")]
    pub source: PathBuf,
    /// Bible file. Default: next to the manuscript with the extension `.figuren.json`.
    #[arg(long, value_name = "FILE")]
    pub bible: Option<PathBuf>,
    #[command(subcommand)]
    pub command: FigurenCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RoleArg {
    /// The narrating voice.
    Narrator,
    /// A character with its own voice.
    Character,
}

#[derive(Debug, Subcommand)]
pub enum FigurenCommand {
    /// List the figures of the bible.
    List,
    /// Add a figure. Names and aliases are unique (case-insensitive).
    Add {
        name: String,
        #[arg(long, value_enum, default_value = "character")]
        role: RoleArg,
        /// Speech traits and style notes (free text).
        #[arg(long)]
        speech: Option<String>,
        /// Mark the entry as uncertain, with the reason.
        #[arg(long, value_name = "REASON")]
        uncertain: Option<String>,
    },
    /// Change role, notes or the uncertainty mark of a figure.
    Set {
        /// Figure id, name or alias.
        figure: String,
        #[arg(long, value_enum)]
        role: Option<RoleArg>,
        #[arg(long)]
        speech: Option<String>,
        #[arg(long, value_name = "REASON", conflicts_with = "certain")]
        uncertain: Option<String>,
        /// Clear the uncertainty mark.
        #[arg(long)]
        certain: bool,
    },
    /// Add an alias to a figure.
    Alias { figure: String, alias: String },
    /// Add a relation from one figure to another (`kind` is free text, e.g. `sister`).
    Relate {
        from: String,
        to: String,
        kind: String,
    },
    /// Add an evidence anchor: block id and codepoint range inside the block.
    Evidence {
        figure: String,
        #[arg(long)]
        block: String,
        /// First codepoint (default 0).
        #[arg(long, default_value_t = 0)]
        start: usize,
        /// One past the last codepoint (default: end of the block).
        #[arg(long)]
        end: Option<usize>,
    },
    /// Check the bible against the manuscript. Exit 0: clean, 3: findings (codes, figure ids,
    /// block ids and offsets, never manuscript text).
    Check,
    /// Suggest names from the text (capitalized words, speech verbs). Suggestions only: nothing
    /// is added. The output contains words of the manuscript.
    Suggest {
        /// Minimum occurrences for a word without a speaker hint.
        #[arg(long, default_value_t = 2)]
        min_count: usize,
        /// Largest number of suggestions.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Debug, Args)]
pub struct OnmlImportArgs {
    /// Manuscript file; the format follows the extension (.txt, .md, .epub, .html, .docx, .typ).
    pub manuscript: PathBuf,
    /// ONML file to write.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    /// Source map to write. Default: next to --out with the extension `.sourcemap.json`.
    #[arg(long, value_name = "FILE")]
    pub map: Option<PathBuf>,
    /// Typst only: map of the blocks to byte spans of the `.typ` file (`typst-map.json`).
    /// Default: next to --out with the extension `.typst-map.json`.
    #[arg(long, value_name = "FILE")]
    pub typst_map: Option<PathBuf>,
    /// Document title. Default: the first chapter title.
    #[arg(long)]
    pub title: Option<String>,
    /// Language of the manuscript (BCP 47).
    #[arg(long, default_value = "de-DE")]
    pub lang: String,
    #[command(flatten)]
    pub typst: TypstSourceArgs,
}

/// How a Typst manuscript is read (ADR 0019); the options apply to `.typ` files only.
#[derive(Debug, Args)]
pub struct TypstSourceArgs {
    /// Further `.typ` files of the same manuscript, read after the first one in the order given
    /// (repeat the option). Each file is read on its own; `#include` is only followed with
    /// --evaluate.
    #[arg(long = "file", value_name = "FILE")]
    pub files: Vec<PathBuf>,
    /// Evaluate the files with `typst eval` instead of reading the syntax tree, so that macros,
    /// `#include` and loops are expanded. Runs only on macOS, only under `sandbox-exec` (no
    /// network, reads only below --root, writes only to a private temporary folder, empty
    /// environment, 30 s, limited output and memory) and needs `typst` 0.15.1 or newer on the
    /// PATH. `@preview` packages are refused. Text from the evaluation has no byte span in the
    /// Typst map (`evaluated`). `#show` rules are not applied.
    #[arg(long)]
    pub evaluate: bool,
    /// Project root of the Typst files: the evaluation reads only below it and the Typst map
    /// names files relative to it. Default: the folder of the manuscript.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct OnmlCheckArgs {
    /// ONML file to check.
    pub file: PathBuf,
    /// The original manuscript the document was made from (imported again, so its extraction
    /// hash must match the source map).
    #[arg(long, value_name = "FILE")]
    pub source: PathBuf,
    /// Source map. Default: next to the ONML file with the extension `.sourcemap.json`.
    #[arg(long, value_name = "FILE")]
    pub map: Option<PathBuf>,
    /// Typst sources: the same options as at the import, so that the extraction is the same.
    #[command(flatten)]
    pub typst: TypstSourceArgs,
}

#[derive(Debug, Subcommand)]
pub enum ModelsCommand {
    /// Catalog with install state and compatibility with the memory available now.
    List,
    /// Download a model and verify it against the manifest hashes.
    Install { id: String },
    /// Re-hash every file of an installed model.
    Verify { id: String },
    /// Delete the installed files of a model.
    Remove { id: String },
    /// Built-in speakers of a model (use with `speak --fixed-voice`). Your own voice profiles
    /// are under `nifelheim voices list`.
    Voices { id: String },
    /// Take over models from the local Hugging Face cache (pinned revision, SHA-256 checked,
    /// no network). Without an id, every catalog model found there is imported.
    ImportHfCache(ImportArgs),
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Catalog model id; default: all that are present in the Hugging Face cache.
    pub id: Option<String>,
    /// Hugging Face hub directory. Default: $HF_HUB_CACHE, else $HF_HOME/hub, else
    /// ~/.cache/huggingface/hub
    #[arg(long, value_name = "DIR")]
    pub hf_cache: Option<PathBuf>,
    /// Copy files instead of hard-linking them.
    #[arg(long)]
    pub copy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EngineKind {
    /// Deterministic engine that writes silence; no model is loaded.
    Mock,
    /// Isolated MLX worker process.
    Worker,
}

impl EngineKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Worker => "worker",
        }
    }
}

#[derive(Debug, Args)]
pub struct SpeakArgs {
    /// Text to speak. Without it (and without --text-file) the text is read from stdin;
    /// `-` also means stdin. Blank lines separate segments (pause/resume granularity).
    pub text: Option<String>,
    /// Read the text from a file (`-`: stdin).
    #[arg(long, value_name = "FILE", conflicts_with = "text")]
    pub text_file: Option<PathBuf>,
    /// Catalog model id (see `nifelheim models list`).
    #[arg(long, value_name = "ID")]
    pub model: String,
    /// Output WAV, MP3 or M4A file (MP3/M4A require FFmpeg).
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    /// Voice profile id (see `nifelheim voices list`); clone and design profiles need
    /// a confirmed voice and a model that supports them.
    #[arg(long, value_name = "ID")]
    pub voice: Option<String>,
    /// Built-in speaker of the model (see `nifelheim models voices <MODEL>`); excludes --voice.
    /// Without either, a model with built-in speakers uses its default.
    #[arg(long, value_name = "ID", conflicts_with = "voice")]
    pub fixed_voice: Option<String>,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
    /// Show CPU/RAM/swap/worker RAM next to the progress and summarize the peaks.
    #[arg(long)]
    pub stats: bool,
}

#[derive(Debug, Subcommand)]
pub enum JobsCommand {
    /// All jobs.
    List,
    /// One job with its confirmed assets.
    Status { id: String },
    /// Pause a job at the next safe point. Only works for a job that runs in this process;
    /// a running `speak` is paused with Ctrl-C.
    Pause { id: String },
    /// Run a paused (or retryable failed) job to completion; confirmed segments are skipped.
    Resume(ResumeArgs),
    /// Cancel a job; confirmed assets stay.
    Cancel { id: String },
}

#[derive(Debug, Args)]
pub struct ResumeArgs {
    pub id: String,
    /// Write the assembled WAV, MP3 or M4A when the job completes.
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
    #[arg(long)]
    pub stats: bool,
}

#[derive(Debug, Args)]
pub struct ResourcesArgs {
    /// Time between readings.
    #[arg(long, value_name = "MS", default_value_t = 1000)]
    pub interval_ms: u64,
    /// Stop after this many readings (default: until interrupted).
    #[arg(long, value_name = "N")]
    pub count: Option<u32>,
}

#[derive(Debug, Args)]
pub struct CastArgs {
    /// Project id; `casting.json` lives in the project directory.
    #[arg(long, value_name = "ID")]
    pub project: String,
    /// The ONML document the casting belongs to (roles, styles, segments). Read only; it is
    /// never written. Needed by every command except `show`, `mode`, `options`, `pin` and `set --clear`.
    #[arg(long, value_name = "FILE", global = true)]
    pub onml: Option<PathBuf>,
    #[command(subcommand)]
    pub command: CastCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CastModeArg {
    /// One voice reads everything.
    #[value(name = "single_narrator")]
    SingleNarrator,
    /// One voice per role.
    Ensemble,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UnsupportedStyleArg {
    /// A finding that blocks the release until decided.
    Review,
    /// A reported fallback to the standard value; the voice never changes.
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SourceClassArg {
    Headings,
    Directories,
    #[value(name = "speaker_labels")]
    SpeakerLabels,
    Directions,
}

#[derive(Debug, Subcommand)]
pub enum CastCommand {
    /// Show mode, model, policy, bindings (with pins), audibility and open notes.
    Show,
    /// Bind a voice to `single` or `role:<id>` by hand (*Bearbeiten*). The assignment is
    /// fixed as a revision: automatic runs leave it alone.
    Set {
        /// `single` or `role:<id>`.
        target: String,
        /// Voice profile id; omit with --clear.
        #[arg(required_unless_present = "clear")]
        voice: Option<String>,
        /// Remove the binding (and its pin).
        #[arg(long, conflicts_with = "voice")]
        clear: bool,
    },
    /// Switch between single narrator and ensemble. Only the mode changes; bindings, role ids
    /// and the .onml stay as they are.
    Mode {
        #[arg(value_enum)]
        mode: CastModeArg,
    },
    /// Model revision (catalog id), handling of unsupported styles, audible or muted source.
    Options(CastOptionsArgs),
    /// Evaluate the casting: roles, voices (rights check), model capabilities. Exit 3 when
    /// findings block the release.
    Check,
    /// Resolved style, voice and fingerprints per spoken segment (ids and hashes only).
    Plan,
    /// *Automatik*: apply proposals to everything that is not pinned and collect the unclear
    /// in the review list. Without --suggest every usable voice of the library is proposed
    /// for each unbound target.
    Auto(CastAutoArgs),
    /// Show or set the sound of `single` or `role:<id>` at assembly; it overrides the voice's
    /// own sound value by value. Given values replace the stored ones, --clear removes all.
    Sound {
        /// `single` or `role:<id>`.
        target: String,
        #[command(flatten)]
        sound: SoundArgs,
    },
    /// Fix the current binding of a target, or release the pin.
    Pin {
        target: String,
        #[arg(long)]
        release: bool,
    },
    /// The review list: findings, skipped and muted source, fallbacks, open notes.
    Review,
}

/// Sound at assembly (ADR 0027). Without a value and without --clear the setting is shown.
#[derive(Debug, Clone, Args)]
pub struct SoundArgs {
    /// High-pass filter in Hz (40 to 150; 0 switches a voice's high-pass off).
    #[arg(long, value_name = "HZ")]
    pub high_pass: Option<f64>,
    /// Bass shelf at 220 Hz in dB (-10 to 0).
    #[arg(long, value_name = "DB", allow_negative_numbers = true)]
    pub low_shelf: Option<f64>,
    /// Cut around 500 Hz against a boxy sound, in dB (-8 to 0).
    #[arg(long, value_name = "DB", allow_negative_numbers = true)]
    pub mud: Option<f64>,
    /// Treble shelf from 3.2 kHz in dB (0 to 8).
    #[arg(long, value_name = "DB")]
    pub air: Option<f64>,
    /// Speed without pitch change (0.85 to 1.25).
    #[arg(long, value_name = "FACTOR")]
    pub tempo: Option<f64>,
    /// Remove every value.
    #[arg(long, conflicts_with_all = ["high_pass", "low_shelf", "mud", "air", "tempo"])]
    pub clear: bool,
}

impl SoundArgs {
    /// The given values; all `None` if none was given.
    pub fn values(&self) -> nifelheim_audio::RoleSound {
        nifelheim_audio::RoleSound {
            high_pass_hz: self.high_pass,
            low_shelf_db: self.low_shelf,
            mud_db: self.mud,
            air_db: self.air,
            tempo: self.tempo,
        }
    }

    /// The new setting from `current`, or `None` to only show it.
    pub fn apply(
        &self,
        current: Option<nifelheim_audio::RoleSound>,
    ) -> Option<Option<nifelheim_audio::RoleSound>> {
        if self.clear {
            return Some(None);
        }
        let given = self.values();
        (given != nifelheim_audio::RoleSound::default())
            .then(|| Some(current.unwrap_or_default().merged(&given)))
    }
}

/// One line per set value, or `neutral`.
pub fn sound_text(sound: Option<&nifelheim_audio::RoleSound>) -> String {
    let Some(s) = sound else {
        return "neutral".to_owned();
    };
    let parts: Vec<String> = [
        s.high_pass_hz.map(|v| format!("high-pass {v} Hz")),
        s.low_shelf_db.map(|v| format!("low-shelf {v} dB")),
        s.mud_db.map(|v| format!("mud {v} dB")),
        s.air_db.map(|v| format!("air {v} dB")),
        s.tempo.map(|v| format!("tempo {v}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "neutral".to_owned()
    } else {
        parts.join(", ")
    }
}

#[derive(Debug, Args)]
pub struct CastOptionsArgs {
    /// Catalog id of the model, e.g. `qwen3-tts-1.7b-base-8bit`.
    #[arg(long, value_name = "ID", conflicts_with = "no_model")]
    pub model: Option<String>,
    /// Forget the model.
    #[arg(long)]
    pub no_model: bool,
    #[arg(long, value_enum)]
    pub unsupported_style: Option<UnsupportedStyleArg>,
    /// Read these source classes aloud.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub audible: Vec<SourceClassArg>,
    /// Keep these source classes silent (they stay listed in the review).
    #[arg(long, value_enum, value_delimiter = ',')]
    pub muted: Vec<SourceClassArg>,
    /// Model of one role in the ensemble: `ROLE=CATALOG-ID`, repeatable. Only this role's parts
    /// become outdated when it changes.
    #[arg(long, value_name = "ROLE=ID")]
    pub role_model: Vec<String>,
    /// Remove the model of this role (it uses the model of the work again), repeatable.
    #[arg(long, value_name = "ROLE")]
    pub no_role_model: Vec<String>,
    /// Preset of one role's model: `ROLE=NAME`, repeatable.
    #[arg(long, value_name = "ROLE=NAME")]
    pub role_preset: Vec<String>,
    /// Remove the preset of this role, repeatable.
    #[arg(long, value_name = "ROLE")]
    pub no_role_preset: Vec<String>,
}

#[derive(Debug, Args)]
pub struct CastAutoArgs {
    /// `TARGET=VOICE[,VOICE...]`, repeatable. Several voices are an open question.
    #[arg(long, value_name = "TARGET=VOICES")]
    pub suggest: Vec<String>,
    /// Let the proposal replace this pinned target (explicit adoption), repeatable.
    #[arg(long, value_name = "TARGET")]
    pub adopt: Vec<String>,
}

/// Project and document an audiobook command works on.
#[derive(Debug, Args)]
pub struct BookArgs {
    /// Project id; the casting, segment versions and exports live in the project directory.
    #[arg(long, value_name = "ID")]
    pub project: String,
    /// The ONML document of the book. Read only.
    #[arg(long, value_name = "FILE")]
    pub onml: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VerdictArg {
    Approve,
    Rerender,
    Reject,
}

#[derive(Debug, Subcommand)]
pub enum AudiobookCommand {
    /// Render plan of a book for a casting file, without a project (dry run). Exit 3 on casting findings.
    Plan(BookPlanArgs),
    /// Render what is missing or outdated; with `--quality-check` check every segment and render faulty ones again.
    Render(BookRenderArgs),
    /// Plan, per-segment state and what blocks the export.
    Status(BookArgs),
    /// Release a version of a segment.
    Approve(BookSegmentArgs),
    /// Turn a version down.
    Reject(BookSegmentArgs),
    /// Use another version of a segment in the montage.
    Select(BookSelectArgs),
    /// Record a listening rating; its verdict releases or turns down the version.
    Rate(BookRateArgs),
    /// Master and export (WAV master, chapter MP3s, M4B, optional FLAC/M4A) and the time map `timemap.json` (segments, pauses and chapters in master frames, plus the peak envelope `peaks`).
    Export(BookExportArgs),
    /// Check the time map of an export against its master WAV (length, PCM hash, adjacent chapters and items, peak envelope: `peaks_differ`) and the encoded files. Exit 3 on findings.
    Timemap(BookTimemapArgs),
    /// Speak a short sample of one role with its cast voice and model, as the render would, and write it as WAV. Stores nothing in the project and starts no job.
    RoleSample(BookRoleSampleArgs),
    /// Peak envelope (50 ms windows, 0 to 255) of the selected or a named version of a segment, or without `--segment` an overview of all segments with their versions. Read only.
    Peaks(BookPeaksArgs),
    /// Anomalies with a time position in the selected versions, read from their peak envelopes: level jumps against the neighbouring segments, dropouts, edge silence, clipping, flat dynamics and uniform pauses of a chapter. The thresholds are provisional defaults; hints for listening, not a verdict on naturalness. Read only, nothing is stored.
    Anomalies(BookAnomaliesArgs),
}

#[derive(Debug, Args)]
pub struct BookAnomaliesArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Level jump: deviation from the neighbouring segments in dB (default 6).
    #[arg(long, value_name = "DB")]
    pub level_jump_db: Option<f64>,
    /// Dropout: shortest inner silent run with an abrupt cut, in ms (default 300).
    #[arg(long, value_name = "MS")]
    pub dropout_ms: Option<u32>,
    /// Dropout: inner silent run counted without an abrupt cut, in ms (default 1200).
    #[arg(long, value_name = "MS")]
    pub dropout_long_ms: Option<u32>,
    /// Silence at a segment edge longer than this, in ms (default 400).
    #[arg(long, value_name = "MS")]
    pub edge_silence_ms: Option<u32>,
    /// Envelope value (0 to 255) at or below which a window is silent (default 3).
    #[arg(long, value_name = "N")]
    pub silence_peak: Option<u8>,
    /// Flat dynamics: coefficient of variation below this (default 0.25).
    #[arg(long, value_name = "CV")]
    pub flat_cv: Option<f64>,
    /// Uniform pauses: coefficient of variation below this (default 0.05).
    #[arg(long, value_name = "CV")]
    pub pause_cv: Option<f64>,
}

#[derive(Debug, Args)]
pub struct BookPeaksArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Segment id; without it the overview of all segments.
    #[arg(long, value_name = "ID")]
    pub segment: Option<String>,
    /// Version number (needs `--segment`); default: the selected version.
    #[arg(long, value_name = "N", requires = "segment")]
    pub version: Option<u32>,
}

#[derive(Debug, Args)]
pub struct BookRoleSampleArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Role id of the document.
    #[arg(long, value_name = "ID")]
    pub role: String,
    /// Text to speak, at most 500 characters; default: a standard sentence of the document's language.
    #[arg(long, value_name = "TEXT")]
    pub text: Option<String>,
    /// WAV file to write.
    #[arg(long, value_name = "FILE.WAV")]
    pub out: PathBuf,
    #[arg(long, value_enum, default_value_t = EngineKind::Mock)]
    pub engine: EngineKind,
}

#[derive(Debug, Args)]
pub struct BookPlanArgs {
    /// The ONML document of the book.
    #[arg(value_name = "BOOK.ONML")]
    pub onml: PathBuf,
    /// Casting file (`casting.json` of a project, or any file of that format).
    #[arg(long, value_name = "FILE")]
    pub casting: PathBuf,
    /// Pause between chapters in ms.
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Args)]
pub struct BookRenderArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[command(flatten)]
    pub opts: RenderOpts,
}

/// Options of a render run (audiobook and dialog).
#[derive(Debug, Args)]
pub struct RenderOpts {
    /// Check every new segment (signal checks, and the transcript comparison with `--asr-model`).
    #[arg(long)]
    pub quality_check: bool,
    /// Renders per segment before it goes to manual review.
    #[arg(long, value_name = "N", default_value_t = 3)]
    pub max_attempts: u32,
    /// Replace this released segment if its plan changed (repeatable).
    #[arg(long, value_name = "SEGMENT")]
    pub allow_replace: Vec<String>,
    /// Render this segment again although its version is current (repeatable).
    #[arg(long, value_name = "SEGMENT")]
    pub rerender: Vec<String>,
    /// Render again segments that failed the check in an earlier run.
    #[arg(long)]
    pub retry_failed: bool,
    /// Local whisper.cpp model file for the transcript comparison. Offline; nothing is downloaded.
    /// Default with `--quality-check`: an installed `ggml-*.bin` in the data directory.
    #[arg(long, value_name = "FILE")]
    pub asr_model: Option<PathBuf>,
    /// whisper.cpp binary.
    #[arg(long, value_name = "FILE", default_value = "whisper-cli")]
    pub asr_binary: PathBuf,
    /// JSON object file name -> transcript text, answers the check instead of a model (testing).
    #[arg(long, value_name = "FILE", hide = true)]
    pub asr_fake: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = EngineKind::Mock)]
    pub engine: EngineKind,
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Args)]
pub struct BookSegmentArgs {
    #[command(flatten)]
    pub book: BookArgs,
    pub segment: String,
    pub version: u32,
}

#[derive(Debug, Args)]
pub struct BookSelectArgs {
    #[command(flatten)]
    pub seg: BookSegmentArgs,
    /// Allow leaving a released version.
    #[arg(long)]
    pub replace_approved: bool,
}

#[derive(Debug, Args)]
pub struct BookRateArgs {
    #[command(flatten)]
    pub seg: BookSegmentArgs,
    /// Pronunciation, 1 to 5.
    #[arg(long, value_name = "1-5")]
    pub pronunciation: u8,
    /// Naturalness, 1 to 5.
    #[arg(long, value_name = "1-5")]
    pub naturalness: u8,
    /// Voice consistency, 1 to 5.
    #[arg(long, value_name = "1-5")]
    pub consistency: u8,
    #[arg(long, value_enum)]
    pub verdict: VerdictArg,
    #[arg(long)]
    pub note: Option<String>,
}

#[derive(Debug, Args)]
pub struct BookTimemapArgs {
    /// Project id; the export lives in its directory.
    #[arg(long, value_name = "ID")]
    pub project: String,
    /// Name of the export directory below `exports/` of the project.
    #[arg(long, default_value = "export")]
    pub name: String,
}

#[derive(Debug, Args)]
pub struct BookExportArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Name of the output directory below `exports/` of the project; with `--out-dir` the file name stem (`<name>.m4b`, reduced to letters, digits, `.`, `_`, `-` and space).
    #[arg(long, default_value = "export")]
    pub name: String,
    /// Write the files into this existing, absolute folder instead of `exports/` of the project. System folders are refused.
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,
    /// With `--out-dir`: replace files that already exist (otherwise `output_exists`).
    #[arg(long)]
    pub replace_existing: bool,
    /// Output sample rate in Hz: 44100 or 48000. Segments with another rate are converted in
    /// memory; the stored versions stay as they are.
    #[arg(long, value_name = "HZ", default_value_t = 48_000, value_parser = parse_output_rate)]
    pub sample_rate: u32,
    /// Target loudness in LUFS.
    #[arg(long, value_name = "LUFS", default_value_t = -18.0, allow_negative_numbers = true)]
    pub lufs: f64,
    /// True-peak ceiling in dBTP.
    #[arg(long, value_name = "DBTP", default_value_t = -1.0, allow_negative_numbers = true)]
    pub true_peak: f64,
    /// Allowed distance from the target in LU.
    #[arg(long, value_name = "LU", default_value_t = 1.0)]
    pub tolerance: f64,
    /// No chapter MP3s.
    #[arg(long)]
    pub no_mp3: bool,
    /// No M4B.
    #[arg(long)]
    pub no_m4b: bool,
    #[arg(long)]
    pub flac: bool,
    #[arg(long)]
    pub m4a: bool,
    /// 32-bit float master instead of 16-bit PCM.
    #[arg(long)]
    pub float_master: bool,
    /// Cover image (PNG or JPEG).
    #[arg(long, value_name = "FILE")]
    pub cover: Option<PathBuf>,
    /// Author tag; default: the author of the document.
    #[arg(long)]
    pub author: Option<String>,
    /// Title tag; default: the title of the document.
    #[arg(long)]
    pub title: Option<String>,
    /// Series tag.
    #[arg(long)]
    pub series: Option<String>,
    /// Position in the series (needs `--series`), 1 to 9999.
    #[arg(long, value_name = "N")]
    pub series_index: Option<u32>,
    /// Narrator tag.
    #[arg(long)]
    pub narrator: Option<String>,
    /// BCP 47 language tag (`de`, `de-DE`); default: the language of the document.
    #[arg(long, value_name = "TAG")]
    pub language: Option<String>,
    /// Leave out the AI disclosure ("KI-generierte Sprecherstimme") in the tags and the time map. Only a person may; it is on by default.
    #[arg(long)]
    pub no_ai_disclosure: bool,
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
    /// Export although segments are unchecked, outdated or faulty, or check errors are open; the reason is logged in the project.
    #[arg(long, value_name = "REASON")]
    pub override_reason: Option<String>,
    /// Check profile overlay (JSON) for the check that runs before the export.
    #[arg(long, value_name = "FILE")]
    pub check_profile: Option<PathBuf>,
}

/// Project a dialog command works on.
#[derive(Debug, Args)]
pub struct DialogProject {
    /// Project id; the dialog (`dialog.json`), casting and segment versions live there.
    #[arg(long, value_name = "ID")]
    pub project: String,
}

#[derive(Debug, Subcommand)]
pub enum DialogCommand {
    /// Check a Markdown dialog file and/or the dialog of a project (with its casting). Exit 3 on findings.
    Check(DialogCheckArgs),
    /// Read a Markdown dialog into the project. Lines that did not change keep their id and asset.
    Import(DialogImportArgs),
    /// Write the dialog of the project as Markdown (to --out, else to stdout).
    Export(DialogExportArgs),
    /// Roles, line ids, pauses and volumes of the stored dialog (no text).
    Show(DialogProject),
    /// The ONML document derived from the dialog (for `cast --onml` and `audiobook ... --onml`).
    Onml(DialogOnmlArgs),
    /// Render plan of the dialog for the project's casting. Exit 3 on casting findings.
    Plan(DialogProject),
    /// Render what is missing or outdated; a changed role renders only its lines.
    Render(DialogRenderArgs),
    /// Per-line state and what blocks the mix.
    Status(DialogProject),
    /// Mix the dialog with the volume of its lines; optionally one file per role on the same time base.
    Mixdown(DialogMixdownArgs),
}

#[derive(Debug, Args)]
pub struct DialogCheckArgs {
    /// Markdown dialog file.
    #[arg(value_name = "DIALOG.MD", required_unless_present = "project")]
    pub file: Option<PathBuf>,
    /// Also check the stored dialog of this project (`dialog.json`) and its casting.
    #[arg(long, value_name = "ID")]
    pub project: Option<String>,
}

#[derive(Debug, Args)]
pub struct DialogImportArgs {
    #[command(flatten)]
    pub project: DialogProject,
    /// Markdown dialog file.
    #[arg(value_name = "DIALOG.MD")]
    pub file: PathBuf,
}

#[derive(Debug, Args)]
pub struct DialogExportArgs {
    #[command(flatten)]
    pub project: DialogProject,
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DialogOnmlArgs {
    #[command(flatten)]
    pub project: DialogProject,
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DialogRenderArgs {
    #[command(flatten)]
    pub project: DialogProject,
    #[command(flatten)]
    pub opts: RenderOpts,
}

#[derive(Debug, Args)]
pub struct DialogMixdownArgs {
    #[command(flatten)]
    pub project: DialogProject,
    /// Name of the output directory below `exports/` of the project.
    #[arg(long, default_value = "dialog")]
    pub name: String,
    /// One WAV per role, as long as the mix, at the offsets of the mix (for an external DAW).
    #[arg(long)]
    pub tracks: bool,
    /// 32-bit float files instead of 16-bit PCM.
    #[arg(long)]
    pub float: bool,
    /// Mix although lines are unchecked, outdated or faulty; the reason is logged in the project.
    #[arg(long, value_name = "REASON")]
    pub override_reason: Option<String>,
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Subcommand)]
pub enum TranscribeCommand {
    /// Recognize an audio file offline and write the editable transcript.
    Run(TranscribeRunArgs),
    /// Extract the first audio stream of a video as mono 16 kHz WAV (needs ffmpeg).
    Extract(ExtractArgs),
    /// Language, speakers, revision and segment times of a transcript (no text).
    Show { file: PathBuf },
    /// Validate a transcript file. Exit 3 on findings.
    Check { file: PathBuf },
    /// Correct text, times, speakers or the language. Segment numbers start at 1.
    Edit(EditArgs),
    /// Write the SRT subtitle file.
    Srt(SubtitleArgs),
    /// Write the WebVTT subtitle file.
    Vtt(SubtitleArgs),
    /// Cues for a video timeline, with frame numbers for a frame rate.
    Handoff(HandoffArgs),
    /// Assign speakers from a file of speaker turns (output of an external diarizer); correct by hand with `edit`.
    Diarize(DiarizeArgs),
}

#[derive(Debug, Args)]
pub struct TranscribeRunArgs {
    /// Audio file (WAV, MP3, FLAC or Ogg).
    pub audio: PathBuf,
    /// Transcript file to write.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    /// Language code (`de`, `en`, ...) or `auto` to let the recognizer detect it.
    #[arg(long, default_value = "auto", value_name = "CODE")]
    pub language: String,
    /// Duration of the audio in ms; read from the header of a WAV file, required for other formats.
    #[arg(long, value_name = "MS")]
    pub duration_ms: Option<u64>,
    /// Local whisper.cpp model file. Offline; nothing is downloaded.
    #[arg(long, value_name = "FILE")]
    pub asr_model: Option<PathBuf>,
    /// whisper.cpp binary.
    #[arg(long, value_name = "FILE", default_value = "whisper-cli")]
    pub asr_binary: PathBuf,
    /// JSON object file name -> transcript text, answers instead of a model (testing).
    #[arg(long, value_name = "FILE", hide = true)]
    pub asr_fake: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ExtractArgs {
    pub video: PathBuf,
    /// WAV file to write.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
}

#[derive(Debug, Args)]
pub struct EditArgs {
    /// Transcript file; changed in place, only if the edit is valid.
    pub file: PathBuf,
    #[command(subcommand)]
    pub op: EditOp,
}

#[derive(Debug, Subcommand)]
pub enum EditOp {
    /// Replace the text of a segment.
    Text {
        index: usize,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Set start and end of a segment in ms.
    Times {
        index: usize,
        start_ms: u64,
        end_ms: u64,
    },
    /// Split a segment at a time into two with the given texts.
    Split {
        index: usize,
        at_ms: u64,
        #[arg(allow_hyphen_values = true)]
        text_a: String,
        #[arg(allow_hyphen_values = true)]
        text_b: String,
    },
    /// Join a segment with the next one.
    Merge { index: usize },
    /// Remove a segment.
    Delete { index: usize },
    /// Insert a segment at its place in time.
    Insert {
        start_ms: u64,
        end_ms: u64,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Set the speaker of a segment; without a name the speaker is cleared.
    Speaker { index: usize, name: Option<String> },
    /// Rename a speaker everywhere.
    RenameSpeaker { from: String, to: String },
    /// Force a language (`de`, `en`, ...); without a code the override is cleared.
    Language { code: Option<String> },
}

#[derive(Debug, Args)]
pub struct SubtitleArgs {
    /// Transcript file.
    pub file: PathBuf,
    /// Subtitle file to write.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SourceKindArg {
    Audio,
    Video,
}

#[derive(Debug, Args)]
pub struct HandoffArgs {
    /// Transcript file.
    pub file: PathBuf,
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    #[arg(long, value_enum, default_value_t = SourceKindArg::Video)]
    pub kind: SourceKindArg,
    /// Frame rate as `25` or `30000/1001`; adds frame numbers to every cue.
    #[arg(long, value_name = "FPS")]
    pub fps: Option<String>,
    /// The source file; its SHA-256 identifies it in the hand-over (no path is stored).
    #[arg(long, value_name = "FILE")]
    pub source: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DiarizeArgs {
    /// Transcript file, changed in place.
    pub file: PathBuf,
    /// JSON array of `{"startMs", "endMs", "speaker"}` turns.
    #[arg(long, value_name = "FILE")]
    pub turns: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MethodArg {
    /// Transcription + re-voicing: the text is spoken again with the target voice.
    Redub,
    /// Convert the recording itself. Not available: no model has passed the gate.
    Direct,
}

#[derive(Debug, Subcommand)]
pub enum ConvertCommand {
    /// The methods and whether they are available.
    Methods,
    /// Give a recording another voice. The source file is only read.
    Run(ConvertRunArgs),
    /// A/B pair at one time point: both windows start together, B matched to A in loudness.
    Ab(ConvertAbArgs),
}

#[derive(Debug, Args)]
pub struct ConvertRunArgs {
    /// Source recording (WAV). Never modified.
    pub source: PathBuf,
    /// Corrected transcript of the source (`transcribe run`, `transcribe edit`).
    #[arg(long, value_name = "FILE")]
    pub transcript: Option<PathBuf>,
    /// Target voice profile.
    #[arg(long, value_name = "ID")]
    pub voice: String,
    /// Model id of the catalog (`models list`).
    #[arg(long, value_name = "ID")]
    pub model: String,
    /// Directory for `output.wav` and `conversion.json`.
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = MethodArg::Redub)]
    pub method: MethodArg,
    /// Confirm that timing and prosody can differ from the original (required for `redub`).
    #[arg(long)]
    pub accept_timing_notice: bool,
    #[arg(long, value_enum, default_value_t = EngineKind::Mock)]
    pub engine: EngineKind,
}

#[derive(Debug, Args)]
pub struct ConvertAbArgs {
    /// Original recording (WAV).
    pub source: PathBuf,
    /// Result of the conversion (WAV).
    pub output: PathBuf,
    /// Time point on the common timeline in ms.
    #[arg(long, value_name = "MS")]
    pub at: u64,
    /// Length of both windows in ms.
    #[arg(long, value_name = "MS", default_value_t = 5000)]
    pub window: u64,
    /// Directory for `a.wav` and `b.wav`.
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum VideoCommand {
    /// Duration, frame rate and audio streams of a video (ffprobe). MP4 and MOV; MKV and WebM only with a codec the MP4 export can copy.
    Probe { video: PathBuf },
    /// Create a video project: a silent video with a script (Markdown with time marks, SRT, VTT), a plain text (`--text`, times distributed automatically) or a video with sound through transcription.
    Import(VideoImportArgs),
    /// Tracks, speakers, segment times, mode, selection and review list of a project (no text).
    Show { dir: PathBuf },
    /// The render plan of a language, what blocks it and notices that do not (`underfilled`). Exit 3 if something blocks it.
    Plan(VideoPlanArgs),
    /// Timing conflicts (overlength, overlap, beyond the video) of a language or all, plus the notice `underfilled` (speech much shorter than its window; information only). Exit 3 on conflicts.
    Conflicts(VideoConflictsArgs),
    /// Propose, apply or take back a retiming (tempo, pause cut) of one segment.
    Retime(VideoRetimeArgs),
    /// Change one place by hand: text, timing, speaker, voice profile, mix, mode, proposals.
    Edit(VideoEditArgs),
    /// Add a target language with the scenes and times of another: texts from a JSON file (segment id -> text).
    Track(VideoAddTrackArgs),
    /// Automatic mode: assign a script, render missing speech, prepare subtitles, collect overlength in the review list.
    Auto(VideoAutoArgs),
    /// Edit mode: jump to the place of a review item (selects it, offers the retiming).
    Open { dir: PathBuf, item: String },
    /// Render the speech of the segments that have none or an outdated one.
    Render(VideoRenderArgs),
    /// Export MP4 (video kept, speaker track(s) only, original sound removed), WAV track, SRT and VTT. Checks the MP4 afterwards.
    Export(VideoExportArgs),
    /// Measure the speech rate of each model from the rendered takes of a language (no rendering, nothing made up); `--adopt` stores it in the settings as the estimate for that model.
    Rate(VideoRateArgs),
    /// Speak a JSON request (text and wished time marks) into a WAV and report the actual durations and marks. For scripts.
    Speak(VideoSpeakArgs),
    /// One video, one text, one dubbed file: create the project (or reuse it), import the text, render the speech, export.
    ///
    /// Does not retime: conflicts are reported (exit 3) and nothing is exported. Exit codes as the single commands. Rendering is the same engine path as `video render`; `--engine mock` is the test mode.
    ///
    /// With `--audio-only` (or an output ending in `.wav`/`.m4a`) the result is one audio file, to be joined with the video by any other tool. Its contract: the audio starts at 0 (the start of the video), its duration equals the video's (to the sample, rounded to the nearest sample; M4A within the encoder's padding), the segments lie exactly at their start times, the original sound is not in it, loudness is only touched by `video edit loudness` (default target -18 LUFS, speaker track only). WAV is 16 bit mono, 48000 Hz or `--sample-rate 44100`; M4A is 48000 Hz AAC. Next to it: `.srt`, `.vtt` and `.timing.json` (id, start, end, take length, text per segment) so other tools can check the fit.
    ///
    /// Joining without nifelheim, for example:
    ///
    /// ffmpeg -i video.mp4 -i ton.wav -map 0:v -map 1:a -c:v copy -c:a aac -shortest out.mp4
    Dub(VideoDubArgs),
}

#[derive(Debug, Args)]
pub struct VideoImportArgs {
    /// Project directory to create (holds `video.json`, speech takes and subtitles).
    pub dir: PathBuf,
    #[arg(long, value_name = "FILE")]
    pub video: PathBuf,
    /// Language of the script or the recognizer (`de`, `en`, ...; `auto` only with --transcribe).
    #[arg(long, default_value = "de", value_name = "CODE")]
    pub language: String,
    /// Script: Markdown with time marks, SRT or WebVTT (detected from the content).
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = ["transcribe", "text"],
        required_unless_present_any = ["transcribe", "text"]
    )]
    pub script: Option<PathBuf>,
    /// Plain text or Markdown without time marks: lines starting with `#` are ignored, blank lines separate paragraphs, sentences become segments and are laid over the video in proportion to their length (a heuristic; see --lead-in, --tail, and `video edit timing` for a real fit).
    #[arg(long, value_name = "FILE", conflicts_with = "transcribe")]
    pub text: Option<PathBuf>,
    #[command(flatten)]
    pub text_options: VideoTextArgs,
    /// Take the script from the video's sound through the transcription studio.
    #[arg(long)]
    pub transcribe: bool,
    /// Speaker name for segments without one.
    #[arg(long, default_value = "Sprecher", value_name = "NAME")]
    pub speaker: String,
    /// Replace an existing project in the directory.
    #[arg(long)]
    pub force: bool,
    /// Local whisper.cpp model file (with --transcribe). Offline; nothing is downloaded.
    #[arg(long, value_name = "FILE")]
    pub asr_model: Option<PathBuf>,
    #[arg(long, value_name = "FILE", default_value = "whisper-cli")]
    pub asr_binary: PathBuf,
    /// JSON object file name -> transcript text, answers instead of a model (testing).
    #[arg(long, value_name = "FILE", hide = true)]
    pub asr_fake: Option<PathBuf>,
}

/// How a plain text (`--text`) is turned into segments.
#[derive(Debug, Args)]
pub struct VideoTextArgs {
    /// Silence before the first sentence (ms), with --text.
    #[arg(long, default_value_t = 1000, value_name = "MS")]
    pub lead_in: u64,
    /// Silence after the last sentence (ms), with --text.
    #[arg(long, default_value_t = 1000, value_name = "MS")]
    pub tail: u64,
    /// Code in the text (`inline` and fenced): skip it with the warning `code_skipped`, or speak it as written.
    #[arg(long, value_enum, default_value = "skip")]
    pub code: VideoCodeArg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VideoCodeArg {
    Skip,
    Speak,
}

#[derive(Debug, Args)]
pub struct VideoPlanArgs {
    pub dir: PathBuf,
    /// Language track.
    #[arg(long, value_name = "CODE")]
    pub track: String,
    /// `underfilled` when the speech fills less than this share (percent) of its window or of the video.
    #[arg(long, default_value_t = 60, value_name = "PERCENT")]
    pub underfill_threshold: u32,
}

#[derive(Debug, Args)]
pub struct VideoTrackArgs {
    pub dir: PathBuf,
    /// Language track.
    #[arg(long, value_name = "CODE")]
    pub track: String,
}

#[derive(Debug, Args)]
pub struct VideoConflictsArgs {
    pub dir: PathBuf,
    /// Only this language; default all.
    #[arg(long, value_name = "CODE")]
    pub track: Option<String>,
    /// `underfilled` when the speech fills less than this share (percent) of its window or of the video.
    #[arg(long, default_value_t = 60, value_name = "PERCENT")]
    pub underfill_threshold: u32,
}

#[derive(Debug, Args)]
pub struct VideoRetimeArgs {
    pub dir: PathBuf,
    #[arg(long, value_name = "CODE")]
    pub track: String,
    #[arg(long, value_name = "ID")]
    pub segment: String,
    /// Apply the proposed retiming.
    #[arg(long, conflicts_with_all = ["undo", "tempo"])]
    pub apply: bool,
    /// Take an applied retiming back.
    #[arg(long, conflicts_with = "tempo")]
    pub undo: bool,
    /// Set the tempo by hand in permille (1150 = 15 % faster), inside the project's limits.
    #[arg(long, value_name = "PERMILLE", requires = "pause_cut")]
    pub tempo: Option<u32>,
    /// Pause cut in ms for --tempo.
    #[arg(long, value_name = "MS", requires = "tempo")]
    pub pause_cut: Option<u64>,
}

#[derive(Debug, Args)]
pub struct VideoEditArgs {
    pub dir: PathBuf,
    #[command(subcommand)]
    pub op: VideoEditOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VideoModeArg {
    Automatic,
    Edit,
}

#[derive(Debug, Subcommand)]
pub enum VideoEditOp {
    /// Replace the text of a segment; start and target end stay.
    Text {
        #[arg(long, value_name = "CODE")]
        track: String,
        segment: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Set start and target end of a segment in ms.
    Timing {
        #[arg(long, value_name = "CODE")]
        track: String,
        segment: String,
        start_ms: u64,
        end_ms: u64,
    },
    /// Give a segment to another speaker of the track.
    Speaker {
        #[arg(long, value_name = "CODE")]
        track: String,
        segment: String,
        name: String,
    },
    /// Voice profile id and model of a speaker in one language.
    Profile {
        #[arg(long, value_name = "CODE")]
        track: String,
        speaker: String,
        #[arg(long, value_name = "ID")]
        voice: Option<String>,
        #[arg(long, value_name = "ID")]
        model: Option<String>,
    },
    /// Gain of the speaker track in the export (dB, -60 to 12). The original sound of the video is always removed.
    Mix {
        #[arg(long, allow_hyphen_values = true, value_name = "DB")]
        speaker_gain: Option<f64>,
    },
    /// Loudness the speaker track is brought to on export (EBU R128 integrated, one gain, no limiter). `--off` leaves it as rendered.
    Loudness {
        /// Target in LUFS (-70 to 0).
        #[arg(
            long,
            allow_hyphen_values = true,
            value_name = "LUFS",
            conflicts_with = "off",
            required_unless_present = "off"
        )]
        target: Option<f64>,
        /// Highest true peak the track may reach in dBTP (-20 to 0); default -1.
        #[arg(long, allow_hyphen_values = true, value_name = "DBTP")]
        peak_ceiling: Option<f64>,
        /// Allowed distance of the result from the target in LU (0 to 10); default 1.
        #[arg(long, value_name = "LU")]
        tolerance: Option<f64>,
        /// Switch the normalization off.
        #[arg(long)]
        off: bool,
    },
    /// Switch between automatic and edit mode; selection and open items stay.
    Mode {
        #[arg(value_enum)]
        mode: VideoModeArg,
    },
    /// Take the proposal of an automatic run for a place fixed by hand.
    Adopt {
        #[arg(long, value_name = "CODE")]
        track: String,
        segment: String,
    },
    /// Drop the proposal; the place keeps its version.
    Discard {
        #[arg(long, value_name = "CODE")]
        track: String,
        segment: String,
    },
}

#[derive(Debug, Args)]
pub struct VideoAddTrackArgs {
    pub dir: PathBuf,
    /// New language.
    #[arg(long, value_name = "CODE")]
    pub language: String,
    /// Language whose scenes and times are taken.
    #[arg(long, value_name = "CODE")]
    pub from: String,
    /// JSON object segment id -> text for the new language.
    #[arg(long, value_name = "FILE")]
    pub texts: PathBuf,
}

#[derive(Debug, Args)]
pub struct VideoEngineArgs {
    /// Catalog model id (see `nifelheim models list`).
    #[arg(long, value_name = "ID")]
    pub model: String,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
    /// Built-in speaker of the model (see `nifelheim models voices <MODEL>`) for lines without a voice profile. Without a profile and without it the model default speaks.
    #[arg(long, value_name = "ID")]
    pub fixed_voice: Option<String>,
}

#[derive(Debug, Args)]
pub struct VideoAutoArgs {
    pub dir: PathBuf,
    #[arg(long, value_name = "CODE")]
    pub track: String,
    /// New script to assign (Markdown, SRT or VTT). Places fixed by hand only get a proposal.
    #[arg(long, value_name = "FILE")]
    pub script: Option<PathBuf>,
    #[arg(long, default_value = "Sprecher", value_name = "NAME")]
    pub speaker: String,
    #[command(flatten)]
    pub engine: VideoEngineArgs,
}

#[derive(Debug, Args)]
pub struct VideoRenderArgs {
    pub dir: PathBuf,
    #[arg(long, value_name = "CODE")]
    pub track: String,
    #[command(flatten)]
    pub engine: VideoEngineArgs,
}

#[derive(Debug, Args)]
pub struct VideoRateArgs {
    pub dir: PathBuf,
    /// Language track whose takes are measured.
    #[arg(long, value_name = "CODE")]
    pub track: String,
    /// Store the measured rate of every named model in the settings (source: rendered takes).
    #[arg(long)]
    pub adopt: bool,
}

#[derive(Debug, Args)]
pub struct VideoExportArgs {
    pub dir: PathBuf,
    #[arg(long, value_name = "CODE")]
    pub track: String,
    /// Another language to carry in the same MP4 as a further speaker and subtitle track
    /// (repeatable; the --track language is the default one). Only with --mp4; the tracks are
    /// named by their language code.
    #[arg(long = "also-track", value_name = "CODE", requires = "mp4")]
    pub also_track: Vec<String>,
    /// The video the project was made for (for --mp4; default: the file the project was imported from). Its hash is checked either way.
    #[arg(long, value_name = "FILE")]
    pub video: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub mp4: Option<PathBuf>,
    /// Speaker track as WAV (16 bit mono, --sample-rate): exactly as long as the video, time zero is the start of the video, the original sound is not in it. No video needed.
    #[arg(long, value_name = "FILE")]
    pub wav: Option<PathBuf>,
    /// The same track as AAC in M4A (always 48 kHz).
    #[arg(long, value_name = "FILE")]
    pub m4a: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub srt: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub vtt: Option<PathBuf>,
    /// Machine-readable timing (`timing.json`): id, start, end, take length and text per segment, sample rate and frame count.
    #[arg(long, value_name = "FILE")]
    pub timing: Option<PathBuf>,
    /// Sample rate of the WAV: 48000 (default) or 44100.
    #[arg(long, value_name = "HZ")]
    pub sample_rate: Option<u32>,
    /// Audio only: refuse --mp4, so that nothing is muxed. Needs --wav or --m4a.
    #[arg(long)]
    pub audio_only: bool,
}

#[derive(Debug, Args)]
pub struct VideoDubArgs {
    /// The video (MP4, MOV; silent or not: the original sound is never kept).
    #[arg(long, value_name = "FILE")]
    pub video: PathBuf,
    /// Plain text or Markdown without time marks (see `video import --text`). Its sentences are first laid over the video by character count; once all are spoken, the windows follow the measured speech (what is left over is shared equally). A reused project keeps its times.
    #[arg(long, value_name = "FILE")]
    pub text: PathBuf,
    /// Language of the text and of the speech (`de`, `en`, ...).
    #[arg(long, value_name = "CODE")]
    pub language: String,
    /// Voice profile of the speaker: id or exact name (`nifelheim voices list`). Recorded in the project and used for the speech; it must be confirmed and fit the model (clone: a model with voice cloning, design: with voice design).
    #[arg(long, value_name = "NAME")]
    pub voice: Option<String>,
    /// Output: an MP4, or with --audio-only a WAV or M4A.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    /// Project directory (default: `<out without extension>.dub` next to the output).
    #[arg(long, value_name = "DIR")]
    pub project_dir: Option<PathBuf>,
    /// Replace an existing project (without it, an existing project is reused and not imported again).
    #[arg(long)]
    pub force: bool,
    /// Write one audio file as long as the video instead of an MP4; SRT, VTT and `timing.json` are written next to it (same name, unless given). Join audio and video with any tool.
    #[arg(long)]
    pub audio_only: bool,
    #[arg(long, value_name = "FILE")]
    pub srt: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub vtt: Option<PathBuf>,
    /// Also the speaker track as WAV (with an MP4 output).
    #[arg(long, value_name = "FILE")]
    pub wav: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub timing: Option<PathBuf>,
    /// Sample rate of the audio file: 48000 (default) or 44100.
    #[arg(long, value_name = "HZ")]
    pub sample_rate: Option<u32>,
    /// Speaker name of the segments.
    #[arg(long, default_value = "Sprecher", value_name = "NAME")]
    pub speaker: String,
    /// `underfilled` when the speech fills less than this share (percent) of the video.
    #[arg(long, default_value_t = 60, value_name = "PERCENT")]
    pub underfill_threshold: u32,
    /// Speaking tempo of every segment in permille (1100 = 10 % faster), inside the project's limits (900 to 1150 unless set otherwise). Applied after the speech is rendered, as a retiming without a pause cut: the takes stay, conflicts are judged at this tempo. Replaces retimings set before and fixes the segments by hand; `video retime --undo` takes it back for one segment.
    #[arg(long, value_name = "PERMILLE")]
    pub tempo: Option<u32>,
    #[command(flatten)]
    pub text_options: VideoTextArgs,
    #[command(flatten)]
    pub engine: VideoEngineArgs,
}

#[derive(Debug, Args)]
pub struct VideoSpeakArgs {
    /// Request JSON (`-` for stdin). See `--schema request`.
    #[arg(long = "in", value_name = "FILE", required_unless_present = "schema")]
    pub input: Option<PathBuf>,
    /// WAV file to write.
    #[arg(long, value_name = "FILE", required_unless_present = "schema")]
    pub out: Option<PathBuf>,
    /// Also write the result JSON to a file (it is on stdout with --json anyway).
    #[arg(long, value_name = "FILE")]
    pub result: Option<PathBuf>,
    /// Print the JSON schema of the request or the result and exit.
    #[arg(long, value_enum, value_name = "WHICH")]
    pub schema: Option<SpeakSchemaArg>,
    /// Catalog model id; without it the `model` of the request is used.
    #[arg(long, value_name = "ID")]
    pub model: Option<String>,
    #[arg(long, value_enum, default_value = "worker")]
    pub engine: EngineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SpeakSchemaArg {
    Request,
    Result,
}

#[derive(Debug, Subcommand)]
pub enum ProductionCommand {
    /// Progress (0 to 100 %, weighted by characters of the spoken text) per work, chapter, role,
    /// model and pass, and the state of every part.
    Status(BookArgs),
    /// The passes (selectors over roles, models, voices, chapters, parts); `--add` and
    /// `--remove` change them. Without any, one pass per model exists.
    Passes(ProdPassesArgs),
    /// Voice one pass (`--pass`) or every pass in turn. A missing model puts the pass in
    /// `awaiting_model` (exit 3) unless the download is consented to. A paused pass is skipped,
    /// and refused if named.
    Run(ProdRunArgs),
    /// Hold a pass back: runs of every pass skip it until `resume`. Does not stop a run that is
    /// in progress (interrupt that with Ctrl-C).
    Pause(ProdPassArgs),
    /// Let a paused pass run again.
    Resume(ProdPassArgs),
    /// Voice a pass again: its missing, outdated and failed parts (`--retry-failed` is implied).
    /// Parts with current audio are kept; released parts stay as they are.
    Retry(ProdRetryArgs),
    /// A chapter to listen to while parts are missing: gaps stand where the audio will be
    /// (length estimated from the parts voiced so far) and are listed. For listening only,
    /// never an export.
    Preview(ProdPreviewArgs),
    /// Release the current, checked parts: `--segment`, `--chapter`, `--pass` or `--all`.
    Approve(ProdApproveArgs),
    /// Write the exchange view: files sorted like the plot with `parts.json`.
    ExportParts(ProdExportPartsArgs),
    /// Check the production state (and with `--parts` the exchange view). Exit 3 on findings.
    Check(ProdCheckArgs),
    /// A new opaque segment id for an element you insert.
    NewId(BookArgs),
    /// Spread the sort keys evenly again (explicit; the order does not change).
    Rebalance(BookArgs),
    /// Correct the manuscript: preview, and with `--apply` adopt the changes. Released parts
    /// are replaced only if named with `--adopt` (exit 3 otherwise).
    UpdateManuscript(ProdUpdateArgs),
    /// Permanent permission to download models from the configured source (default off).
    DownloadPermission(ProdPermissionArgs),
    /// Lock state of the approved parts against agents: per part, chapter and work `locked`,
    /// `unlocked` or `open` (ADR 0021). Reads only.
    Locks(BookArgs),
    /// Lift the lock of approved parts (`--segment`, `--chapter`, `--pass` or `--all`) so an
    /// agent may change them. A person is never locked; this is for the record, with a
    /// snapshot of the text state taken first.
    Unlock(ProdUnlockArgs),
    /// Set the lock again for parts unchanged since the unlock; changed parts are reported
    /// (exit 3) and need a new approval.
    Relock(ProdRelockArgs),
    /// The protocol of lock changes and refused agent changes (`audiobook/audit.jsonl`).
    Audit(ProdAuditArgs),
    /// Lifts of the lock one agent client may make per hour (default 20; 0 forbids them).
    /// Without a value the current limit is shown.
    UnlockLimit(ProdUnlockLimitArgs),
}

/// What a lock command reaches (as in `production approve`).
#[derive(Debug, Args)]
pub struct ProdLockScopeArgs {
    #[arg(long, value_name = "ID", conflicts_with_all = ["chapter", "pass", "all"])]
    pub segment: Vec<String>,
    #[arg(long, value_name = "ID", conflicts_with_all = ["pass", "all"])]
    pub chapter: Option<String>,
    #[arg(long, value_name = "ID", conflicts_with = "all")]
    pub pass: Option<String>,
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct ProdUnlockArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[command(flatten)]
    pub scope: ProdLockScopeArgs,
    /// Why (up to 200 characters); goes to the protocol.
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,
    /// Who lifts the lock (kept in the protocol).
    #[arg(long, value_name = "NAME", default_value = "cli")]
    pub by: String,
}

#[derive(Debug, Args)]
pub struct ProdRelockArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[command(flatten)]
    pub scope: ProdLockScopeArgs,
    /// Who sets the lock again (kept in the protocol).
    #[arg(long, value_name = "NAME", default_value = "cli")]
    pub by: String,
}

#[derive(Debug, Args)]
pub struct ProdAuditArgs {
    /// Project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
}

#[derive(Debug, Args)]
pub struct ProdUnlockLimitArgs {
    /// New limit per client and hour.
    pub set: Option<u32>,
}

#[derive(Debug, Args)]
pub struct ProdPassesArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Add a pass with this id (`[a-z0-9-]`, up to 40 characters).
    #[arg(long, value_name = "ID", conflicts_with = "remove")]
    pub add: Option<String>,
    /// Remove this pass.
    #[arg(long, value_name = "ID")]
    pub remove: Option<String>,
    /// Selector of `--add`: roles (repeatable, comma separated).
    #[arg(long, value_delimiter = ',', requires = "add")]
    pub role: Vec<String>,
    /// Selector of `--add`: models as `id@revision`.
    #[arg(long, value_delimiter = ',', requires = "add")]
    pub model: Vec<String>,
    /// Selector of `--add`: voices.
    #[arg(long, value_delimiter = ',', requires = "add")]
    pub voice: Vec<String>,
    /// Selector of `--add`: chapters.
    #[arg(long, value_delimiter = ',', requires = "add")]
    pub chapter: Vec<String>,
    /// Selector of `--add`: parts.
    #[arg(long, value_delimiter = ',', requires = "add")]
    pub segment: Vec<String>,
    /// Voice the parts of one voice together (default: plot order).
    #[arg(long, requires = "add")]
    pub by_voice: bool,
}

#[derive(Debug, Args)]
pub struct ProdRunArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[command(flatten)]
    pub opts: RenderOpts,
    /// Run only this pass.
    #[arg(long, value_name = "ID")]
    pub pass: Option<String>,
    /// Consent to download missing models of this run from the configured source.
    #[arg(long)]
    pub allow_download: bool,
}

#[derive(Debug, Args)]
pub struct ProdPassArgs {
    /// Project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
    /// The pass.
    #[arg(value_name = "PASS")]
    pub pass: String,
}

#[derive(Debug, Args)]
pub struct ProdRetryArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[command(flatten)]
    pub opts: RenderOpts,
    /// The pass.
    #[arg(value_name = "PASS")]
    pub pass: String,
    /// Consent to download missing models of this run from the configured source.
    #[arg(long)]
    pub allow_download: bool,
}

#[derive(Debug, Args)]
pub struct ProdPreviewArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// The chapter to assemble.
    #[arg(long, value_name = "ID")]
    pub chapter: String,
    /// Where to write the WAV file.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
    /// Pause between chapters in ms.
    #[arg(long, value_name = "MS")]
    pub chapter_gap_ms: Option<u32>,
}

#[derive(Debug, Args)]
pub struct ProdApproveArgs {
    #[command(flatten)]
    pub book: BookArgs,
    #[arg(long, value_name = "ID", conflicts_with_all = ["chapter", "pass", "all"])]
    pub segment: Vec<String>,
    #[arg(long, value_name = "ID", conflicts_with_all = ["pass", "all"])]
    pub chapter: Option<String>,
    #[arg(long, value_name = "ID", conflicts_with = "all")]
    pub pass: Option<String>,
    #[arg(long)]
    pub all: bool,
    /// Who releases (kept in the approval history).
    #[arg(long, value_name = "NAME", default_value = "cli")]
    pub by: String,
}

#[derive(Debug, Args)]
pub struct ProdExportPartsArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// Directory of the view (created).
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
    /// Write WAV files instead of the stored form (FLAC where stored).
    #[arg(long)]
    pub wav: bool,
}

#[derive(Debug, Args)]
pub struct ProdCheckArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// An exchange view to check against the document and the store.
    #[arg(long, value_name = "DIR")]
    pub parts: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ProdUpdateArgs {
    #[command(flatten)]
    pub book: BookArgs,
    /// The new import of the work (TXT, Markdown, EPUB, HTML or DOCX, by extension).
    #[arg(long, value_name = "FILE")]
    pub manuscript: PathBuf,
    /// Apply the corrections and write the new document to `--out`.
    #[arg(long, requires = "out")]
    pub apply: bool,
    /// Adopt the change of this released part (repeatable). Other parts are adopted on `--apply`.
    #[arg(long, value_name = "ELEMENT", requires = "apply")]
    pub adopt: Vec<String>,
    /// Where `--apply` writes the new ONML document (never the input file).
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
    /// Show the text of changed, removed and added parts (default: ids and lengths only).
    #[arg(long)]
    pub show_text: bool,
}

#[derive(Debug, Args)]
pub struct ProdPermissionArgs {
    /// `on` or `off`; without it the current setting is shown.
    #[arg(value_enum)]
    pub set: Option<OnOff>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

/// `--sample-rate`: only 44100 and 48000 are accepted.
fn parse_output_rate(s: &str) -> Result<u32, String> {
    match s {
        "44100" => Ok(44_100),
        "48000" => Ok(48_000),
        _ => Err("only 44100 or 48000 Hz are supported".to_owned()),
    }
}
