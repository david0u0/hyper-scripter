use crate::config::{Alias, Config, Iter as AliasArgIter, PromptLevel, Recent};
use crate::env_pair::EnvPair;
use crate::error::Result;
use crate::list::Grouping;
use crate::path;
use crate::query::{EditQuery, ListQuery, RangeQuery, ScriptOrDirQuery, ScriptQuery};
use crate::script_type::{ScriptFullType, ScriptType};
use crate::tag::TagSelector;
use crate::to_display_args;
use crate::Either;
use clap::{
    error::ErrorKind as ClapErrorKind, CommandFactory, Error as ClapError, Parser, ValueEnum,
};
use serde::Serialize;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use supplement::Supplement;

mod tags;
pub use tags::*;
mod help_str;
mod types;
use help_str::*;
pub use types::*;

#[derive(Parser, Debug, Serialize, Supplement)]
pub struct RootArgs {
    #[arg(short = 'H', long, help = "Path to hyper script home")]
    pub hs_home: Option<String>,
    #[arg(long, hide = true)]
    pub dump_args: bool,
    #[arg(long, global = true, help = "Don't record history")]
    pub no_trace: bool,
    #[arg(
        long,
        global = true,
        conflicts_with = "no_trace",
        help = "Don't affect script time order (but still record history and affect time filter)"
    )]
    pub humble: bool,
    #[arg(short = 'A', long, global = true, help = "Show scripts NOT within recent days", conflicts_with_all = ["all"])]
    pub archaeology: bool,
    #[arg(long)]
    pub no_alias: bool,
    #[arg(
        short,
        long,
        global = true,
        conflicts_with = "all",
        help = "Select by tags, e.g. `all,^remove`"
    )]
    pub select: Vec<TagSelector>,
    #[arg(
        long,
        conflicts_with = "all",
        num_args = 1,
        help = "Toggle named selector temporarily"
    )]
    pub toggle: Vec<String>, // TODO: new type?
    #[arg(
        short,
        long,
        global = true,
        conflicts_with = "recent",
        help = "Shorthand for `-s=all,^remove --timeless`"
    )]
    pub all: bool,
    #[arg(long, global = true, help = "Show scripts within recent days.")]
    pub recent: Option<u32>,
    #[arg(
        long,
        global = true,
        help = "Show scripts of all time.",
        conflicts_with = "recent"
    )]
    pub timeless: bool,
    #[arg(long, value_enum, help = "Prompt level of fuzzy finder.")]
    pub prompt_level: Option<PromptLevel>,
}

#[derive(Parser, Debug, Serialize, Supplement)]
#[command(about, author, version)]
pub struct Root {
    #[arg(skip)]
    #[serde(skip)]
    is_from_alias: bool,
    #[command(flatten)]
    pub root_args: RootArgs,
    #[command(subcommand)]
    pub subcmd: Option<Subs>,
}

pub struct ArgsIter<'a, T> {
    base_args: &'a [T],
    add_run: bool,
    after_args: Option<AliasArgIter<'a>>,
    remaining_args: &'a [String],
}
impl<'a, T> Clone for ArgsIter<'a, T> {
    fn clone(&self) -> Self {
        ArgsIter {
            base_args: self.base_args,
            after_args: self.after_args,
            remaining_args: self.remaining_args,
            add_run: self.add_run,
        }
    }
}
impl<'a, T> Copy for ArgsIter<'a, T> {}
impl<'a, T: 'a + AsRef<str>> ArgsIter<'a, T> {
    fn non_base_iter(&self) -> impl Iterator<Item = &'a str> {
        let it1 = if self.add_run { Some("run") } else { None }.into_iter();
        let it2 = self.after_args.into_iter().flatten();
        let it3 = self.remaining_args.iter().map(|s| s.as_str());
        it1.chain(it2).chain(it3)
    }
    fn non_base_iter_with_trailing(&self) -> impl Iterator<Item = &'a str> {
        let enabled = self.non_base_iter().next() == Some("run");
        let it = self.non_base_iter();
        TrailingIter {
            it,
            enabled,
            do_escape_next: false,
            first: true,
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &'a str> {
        let it1 = self.base_args.iter().map(AsRef::as_ref);
        it1.chain(self.non_base_iter_with_trailing())
    }
}
impl<'a, T: 'a + AsRef<str>> std::fmt::Debug for ArgsIter<'a, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v: Vec<&str> = self.iter().collect();
        write!(f, "{v:?}")
    }
}

struct TrailingIter<I> {
    it: I,
    enabled: bool,
    do_escape_next: bool,
    first: bool,
}
impl<'a, I: Iterator<Item = &'a str>> Iterator for TrailingIter<I> {
    type Item = &'a str;
    fn next(&mut self) -> Option<Self::Item> {
        if !self.enabled || self.first {
            self.first = false;
            return self.it.next();
        }
        if self.do_escape_next {
            self.do_escape_next = false;
            self.enabled = false;
            return Some("--");
        }

        let next = self.it.next();
        if let Some(next) = next {
            if next == "--" {
                self.enabled = false;
            } else if next == "-" || !next.starts_with("-") {
                // TODO: This breaks with `hs run -s hide -p`... Because "hide" will cause an escape
                self.do_escape_next = true;
            }
        }
        next
    }
}

#[derive(Parser, Debug, Serialize)]
#[command(disable_help_flag = true, disable_help_subcommand = true)]
pub struct AliasRoot {
    #[command(flatten)]
    pub root_args: RootArgs,

    #[arg(allow_hyphen_values = true)]
    pub subcmd: Vec<String>,
}
impl AliasRoot {
    fn find_alias<'a>(&'a self, conf: &'a Config) -> (Option<&'a Alias>, &'a [String]) {
        if self.root_args.no_alias {
            return (None, &self.subcmd);
        }
        match self.subcmd.first() {
            None => (None, &[]),
            Some(first) => {
                if let Some(alias) = conf.alias.get(first) {
                    log::info!("別名 {} => {:?}", first, alias);
                    (Some(alias), &self.subcmd[1..])
                } else {
                    (None, &self.subcmd)
                }
            }
        }
    }
    pub fn expand_alias<'a, T: 'a + AsRef<str>>(
        &'a self,
        args: &'a [T],
        conf: &'a Config,
    ) -> Either<ArgsIter<'a, T>, Vec<String>> {
        let (alias, remaining_args) = self.find_alias(conf);
        let (after_args, alias_len) = if let Some(alias) = alias {
            let (is_shell, after_args) = alias.args();

            if is_shell {
                // shell 別名，完全無視開頭的參數（例如 `hs -s tag -H path/to/home`）
                let remaining_args = remaining_args
                    .iter()
                    .map(|s| to_display_args(s).to_string());
                let ret: Vec<_> = after_args
                    .map(ToOwned::to_owned)
                    .chain(remaining_args)
                    .collect();
                return Either::Two(ret);
            }
            (Some(after_args), 1)
        } else {
            (None, 0)
        };

        let mut add_run = false;
        let mut base_len = args.len() - remaining_args.len() - alias_len;
        if args[base_len - 1].as_ref() == "--" {
            add_run = true;
            base_len -= 1;
        }
        let base_args = &args[..base_len];
        let new_args = ArgsIter {
            base_args,
            after_args,
            remaining_args,
            add_run,
        };

        // log::trace!("新的參數為 {:?}", new_args);
        Either::One(new_args)
    }
}

#[derive(Parser, Debug, Serialize, Supplement)]
#[command(disable_help_subcommand = true, args_override_self = true)]
pub enum Subs {
    #[command(external_subcommand)]
    Other(Vec<String>),
    #[command(
        about = "Prints this message, the help of the given subcommand(s), or a script's help message."
    )]
    Help { args: Vec<String> },
    #[command(hide = true)]
    LoadUtils,
    #[command(about = "Migrate the database")]
    Migrate,
    #[command(about = "Edit hyper script")]
    Edit {
        #[arg(long, short = 'T', help = TYPE_HELP)]
        ty: Option<ScriptFullType>,
        #[arg(long, short)]
        no_template: bool,
        #[arg(long, short, help = TAGS_HELP)]
        tags: Option<TagSelector>,
        #[arg(long, short, help = "Create script without invoking the editor")]
        fast: bool,
        #[arg(default_value = "?", help = EDIT_QUERY_HELP)]
        edit_query: Vec<EditQuery<ListQuery>>,
        #[arg(last = true)]
        content: Vec<String>,
    },
    #[command(about = "Manage alias", disable_help_flag = true)]
    Alias {
        #[arg(
            long,
            short,
            requires = "before",
            conflicts_with = "after",
            help = "Unset an alias."
        )]
        unset: bool,
        before: Option<String>,
        #[arg(allow_hyphen_values = true)]
        after: Vec<String>,
    },

    #[command(about = "Print the path to script")]
    Config,
    #[command(about = "Run the script", disable_help_flag = true)]
    Run {
        #[arg(
            long,
            short,
            help = "Always run script with caution",
            conflicts_with = "no_caution"
        )]
        caution: bool,
        #[arg(long, help = "Run caution scripts without warning")]
        no_caution: bool,
        #[arg(long, help = "Add a dummy run history instead of actually running it")]
        dummy: bool,
        #[arg(long, short)]
        repeat: Option<u64>,
        #[clap(
            short,
            long,
            num_args = 0..=1,
            default_value = None,
            default_missing_value = "all",
            require_equals = true,
            value_enum,
            help = "Use arguments from last run")
        ]
        previous: Option<HistoryDisplay>,
        #[arg(
            long,
            short = 'E',
            requires = "previous",
            help = "Raise an error if --previous is given but there is no previous run"
        )]
        error_no_previous: bool,
        #[arg(long, short, requires = "previous", help = "")]
        dir: Option<PathBuf>,
        #[arg(default_value = "-", help = SCRIPT_QUERY_HELP)]
        script_query: ScriptQuery,
        #[arg(
            help = "Command line args to pass to the script",
            allow_hyphen_values = true
        )]
        args: Vec<String>,
    },
    #[command(about = "Execute the script query and get the exact file")]
    Which {
        #[arg(default_value = "-", help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
    },
    #[command(about = "Print the script to standard output")]
    Cat {
        #[arg(default_value = "-", help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
        #[arg(long, help = "Read with other program, e.g. bat")]
        with: Option<String>,
    },
    #[command(about = "Remove the script")]
    RM {
        #[arg(required = true, help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
        #[arg(
            long,
            help = "Actually remove scripts, rather than hiding them with tag."
        )]
        purge: bool,
    },
    #[command(about = "Set recent filter")]
    Recent { recent_filter: Option<Recent> },
    #[command(about = "List hyper scripts")]
    LS(List),
    #[command(about = "Manage script types")]
    Types(Types),
    #[command(about = "Copy the script to another one")]
    CP {
        #[arg(long, short, help = TAGS_HELP)]
        tags: Option<TagSelector>,
        #[arg(help = SCRIPT_QUERY_HELP)]
        origin: ListQuery,
        #[arg(help = EDIT_CONCRETE_QUERY_HELP)]
        new: EditQuery<ScriptOrDirQuery>,
    },
    #[command(about = "Move the script to another one")]
    MV {
        #[arg(long, short = 'T', help = TYPE_HELP)]
        ty: Option<ScriptType>,
        #[arg(long, short, help = TAGS_HELP)]
        tags: Option<TagSelector>,
        #[arg(help = LIST_QUERY_HELP)]
        origin: ListQuery,
        #[arg(help = EDIT_CONCRETE_QUERY_HELP)]
        new: Option<EditQuery<ScriptOrDirQuery>>,
    },
    #[command(about = "Manage script tags")]
    Tags {
        #[command(subcommand)]
        subcmd: Option<Tags>,
    },
    #[command(about = "Manage script history")]
    History {
        #[command(subcommand)]
        subcmd: History,
    },
    #[command(about = "Monitor hs process")]
    Top {
        #[arg(long, short, help = "Wait for all involved processes to halt")]
        wait: bool,
        #[arg(long, help = "Run event ID")]
        id: Vec<u64>,
        #[arg(help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
    },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, ValueEnum)]
pub enum HistoryDisplay {
    Env,
    Args,
    All,
}
impl HistoryDisplay {
    pub fn show_args(&self) -> bool {
        match self {
            Self::Args | Self::All => true,
            Self::Env => false,
        }
    }
    pub fn show_env(&self) -> bool {
        match self {
            Self::Env | Self::All => true,
            Self::Args => false,
        }
    }
}

#[derive(Parser, Debug, Serialize, Supplement)]
pub enum History {
    RM {
        #[arg(short, long)]
        dir: Option<PathBuf>, // FIXME: this flag isn't working...
        #[arg(long, default_value = "args", value_enum)]
        display: HistoryDisplay,
        #[arg(long)]
        no_humble: bool,
        #[arg(required = true,  help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
        #[arg(last = true)]
        range: RangeQuery,
    },
    // TODO: 好想把它寫在 history rm 裡面...
    #[command(
        name = "rm-id",
        about = "Remove an event by it's id.\nUseful if you want to keep those illegal arguments from polluting the history."
    )]
    RMID {
        event_id: u64,
    },
    #[command(about = "Humble an event by it's id")]
    Humble {
        event_id: u64,
    },
    Show {
        #[arg(default_value = "-", help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
        #[arg(short, long, default_value = "10")]
        limit: u32,
        #[arg(long)]
        with_name: bool,
        #[arg(long)]
        no_humble: bool,
        #[arg(short, long, default_value = "0")]
        offset: u32,
        #[arg(short, long)]
        dir: Option<PathBuf>,
        #[arg(long, default_value = "args", value_enum)]
        display: HistoryDisplay,
    },
    Neglect {
        #[arg(required = true,  help = LIST_QUERY_HELP)]
        queries: Vec<ListQuery>,
    },
    #[command(disable_help_flag = true)]
    Amend {
        event_id: u64,
        #[arg(short, long)]
        env: Vec<EnvPair>,
        #[arg(long, conflicts_with = "env")]
        no_env: bool,
        #[arg(
            help = "Command line args to pass to the script",
            allow_hyphen_values = true
        )]
        args: Vec<String>,
    },
    Tidy,
}

#[derive(Parser, Debug, Serialize, Default, Supplement)]
#[command(args_override_self = true)]
pub struct List {
    // TODO: 滿滿的其它排序/篩選選項
    #[arg(short, long, help = "Show verbose information.")]
    pub long: bool,
    #[arg(long, default_value = "tag", value_enum, help = "Grouping style.")]
    pub grouping: Grouping,
    #[arg(long, help = "Limit the amount of scripts found.")]
    pub limit: Option<NonZeroUsize>,
    #[arg(long, help = "No color and other decoration.")]
    pub plain: bool,
    #[arg(
        long,
        help = "Define the formatting for each script.",
        conflicts_with = "long",
        default_value = "{{name}}({{ty}})"
    )]
    pub format: String,
    #[arg(help = LIST_QUERY_HELP)]
    pub queries: Vec<ListQuery>,
}

fn set_home(p: &Option<String>, create_on_missing: bool, init_conf: bool) -> Result {
    path::set_home(p.as_ref(), create_on_missing)?;
    if init_conf {
        Config::init()?;
    }
    Ok(())
}

fn print_help<S: AsRef<str>>(cmds: impl IntoIterator<Item = S>) {
    // 從 clap 的 parse_help_subcommand 函式抄的，不曉得有沒有更好的做法
    let c = Root::command();
    let mut clap = &c;
    let mut had_found = false;
    for cmd in cmds {
        let cmd = cmd.as_ref();
        if let Some(sub) = clap.find_subcommand(cmd) {
            clap = sub;
            had_found = true;
        } else if !had_found {
            return;
        }
    }
    let mut clap = clap.clone();
    let _ = clap.print_help();
    println!();
    std::process::exit(0);
}

fn new_err(err: ClapError) -> ArgsResult {
    ArgsResult::Err(err)
}

macro_rules! map_clap_res {
    ($res:expr) => {{
        match $res {
            Err(err) => return Ok(new_err(err)),
            Ok(t) => t,
        }
    }};
}
fn handle_maybe_run<'a, T>(mut iter: ArgsIter<'a, T>) -> Result<Root, ClapError>
where
    T: AsRef<str> + 'a,
{
    log::debug!("handle_maybe_run: {iter:?}");
    match Root::try_parse_from(iter.iter()) {
        Err(err) => {
            log::info!("參數解析失敗 {:?}: {err}", err.kind());
            match err.kind() {
                ClapErrorKind::DisplayHelp | ClapErrorKind::DisplayVersion => return Err(err),
                _ => (),
            }

            // Check if it's something like `hs --dummy`. If not, raise the error.
            let first_non_base = iter.non_base_iter().next();
            if first_non_base.map(|x| x.starts_with("-")) != Some(true) {
                return Err(err);
            }
            log::info!("參數解析失敗，加上 run 再解析一次");
        }
        Ok(Root {
            subcmd: Some(Subs::Other(_)),
            ..
        }) => {
            log::info!("External subcommand");
        }
        Ok(obj) => return Ok(obj),
    }

    iter.add_run = true;
    log::debug!("After adding run: {iter:?}");
    Root::try_parse_from(iter.iter())
}

fn handle_alias_args(args: Vec<String>) -> Result<ArgsResult> {
    match AliasRoot::try_parse_from(&args) {
        Ok(alias_root) => {
            log::info!("別名命令行物件 {:?}", alias_root);
            set_home(&alias_root.root_args.hs_home, true, true)?;
            let mut root = match alias_root.expand_alias(&args, Config::get()) {
                Either::One(new_args) => map_clap_res!(handle_maybe_run(new_args)),
                Either::Two(new_args) => {
                    return Ok(ArgsResult::Shell {
                        args: new_args,
                        dump_args: alias_root.root_args.dump_args,
                    });
                }
            };
            root.is_from_alias = true;
            Ok(ArgsResult::Normal(root))
        }
        Err(e) => {
            log::warn!(
                "解析別名參數出錯（應和 root_args 有關，如 --select 無值）：{}",
                e
            );
            map_clap_res!(Root::try_parse_from(args)); // NOTE: 不要讓這個錯誤傳上去，而是讓它掉入 Root::try_parse_from 中再來報錯
            unreachable!()
        }
    }
}

impl Root {
    /// 若帶了 --no-alias 選項，或是補全模式，我們可以把設定腳本之家（以及載入設定檔）的時間再推遲
    /// 在補全模式中意義重大，因為使用者可能會用 -H 指定別的腳本之家
    pub fn set_home_unless_from_alias(&self, create_on_missing: bool, init_conf: bool) -> Result {
        if !self.is_from_alias {
            set_home(&self.root_args.hs_home, create_on_missing, init_conf)?;
        }
        Ok(())
    }
    pub fn from_args(root_args: RootArgs) -> Self {
        Root {
            is_from_alias: false,
            subcmd: None,
            root_args,
        }
    }
    pub fn sanitize_flags(&mut self, bang: bool) {
        if bang {
            self.root_args.timeless = true;
            self.root_args.select = vec!["all".parse().unwrap()];
        } else if self.root_args.all {
            self.root_args.timeless = true;
            self.root_args.select = vec!["all,^remove".parse().unwrap()];
        }
    }
    pub fn sanitize(&mut self) -> std::result::Result<(), ClapError> {
        match &mut self.subcmd {
            Some(Subs::Help { args }) => {
                print_help(args.iter());
            }
            Some(Subs::Tags { subcmd: Some(tags) }) => {
                tags.sanitize()?;
            }
            None => {
                log::info!("無參數模式");
                self.subcmd = Some(Subs::Edit {
                    edit_query: vec![EditQuery::Query(ListQuery::Query(Default::default()))],
                    ty: None,
                    content: vec![],
                    tags: None,
                    fast: false,
                    no_template: false,
                });
            }
            _ => (),
        }
        self.sanitize_flags(false);
        Ok(())
    }
}

pub enum ArgsResult {
    Normal(Root),
    Completion(Vec<String>),
    Shell { dump_args: bool, args: Vec<String> },
    Err(ClapError),
}

pub fn handle_args(args: Vec<String>) -> Result<ArgsResult> {
    if args.get(1).map(String::as_str) == Some("completion-subsystem") {
        return Ok(ArgsResult::Completion(args));
    }
    let mut root = handle_alias_args(args)?;
    if let ArgsResult::Normal(root) = &mut root {
        log::debug!("命令行物件：{:?}", root);
        map_clap_res!(root.sanitize());
    }
    Ok(root)
}

#[cfg(test)]
mod test {
    use super::*;
    fn try_build_args(args: &str) -> Result<Root, ClapError> {
        let v: Vec<_> = std::iter::once("hs")
            .chain(args.split(' '))
            .map(|s| s.to_owned())
            .collect();
        match handle_args(v).unwrap() {
            ArgsResult::Normal(root) => Ok(root),
            ArgsResult::Err(err) => Err(err),
            _ => panic!(),
        }
    }
    fn build_args(args: &str) -> Root {
        try_build_args(args).unwrap()
    }
    fn is_args_eq(arg1: &Root, arg2: &Root) -> bool {
        let json1 = serde_json::to_value(arg1).unwrap();
        let json2 = serde_json::to_value(arg2).unwrap();
        json1 == json2
    }
    #[test]
    fn test_strange_set_alias() {
        let args = build_args("alias trash -s remove");
        assert_eq!(args.root_args.select, vec!["remove".parse().unwrap()]);

        let args = build_args("alias trash -- -s remove");
        assert_eq!(args.root_args.select, vec![]);
        match &args.subcmd {
            Some(Subs::Alias {
                unset,
                after,
                before: Some(before),
            }) => {
                assert_eq!(*unset, false);
                assert_eq!(before, "trash");
                assert_eq!(after, &["-s", "remove"]);
            }
            _ => panic!("{:?} should be alias...", args),
        }
    }
    #[test]
    fn test_displaced_no_alias() {
        let ll = build_args("ll");
        assert!(!ll.root_args.no_alias);
        assert!(is_args_eq(&ll, &build_args("ls -l")));

        try_build_args("ll --no-alias").expect_err("ll 即 ls -l，不該有 --no-alias 作參數");

        let run_ll = build_args("--no-alias ll");
        assert!(run_ll.root_args.no_alias);
        assert!(is_args_eq(&run_ll, &build_args("--no-alias run ll")));

        let run_some_script = build_args("some-script --no-alias");
        assert!(!run_some_script.root_args.no_alias);
        let run_some_script_no_alias = build_args("--no-alias some-script");
        assert!(run_some_script_no_alias.root_args.no_alias);
    }
    #[test]
    fn test_strange_alias() {
        let args = build_args("-s e e -t e something -T e");
        assert_eq!(args.root_args.select, vec!["e".parse().unwrap()]);
        assert_eq!(args.root_args.all, false);
        match &args.subcmd {
            Some(Subs::Edit {
                edit_query,
                tags,
                ty,
                content,
                ..
            }) => {
                let query = match &edit_query[0] {
                    EditQuery::Query(ListQuery::Query(query)) => query,
                    _ => panic!(),
                };
                assert_eq!(query, &"something".parse().unwrap());
                assert_eq!(tags, &"e".parse().ok());
                assert_eq!(ty, &"e".parse().ok());
                assert_eq!(content, &Vec::<String>::new());
            }
            _ => {
                panic!("{:?} should be edit...", args);
            }
        }

        let args = build_args("la -l");
        assert_eq!(args.root_args.all, true);
        assert_eq!(args.root_args.select, vec!["all,^remove".parse().unwrap()]);
        match &args.subcmd {
            Some(Subs::LS(opt)) => {
                assert_eq!(opt.long, true);
                assert_eq!(opt.queries.len(), 0);
            }
            _ => {
                panic!("{:?} should be edit...", args);
            }
        }
    }
    #[test]
    fn test_multi_edit() {
        assert!(is_args_eq(
            &build_args("edit -- a b c"),
            &build_args("edit ? -- a b c")
        ));

        let args = build_args("edit a ? * -- x y z");
        match args.subcmd {
            Some(Subs::Edit {
                edit_query,
                content,
                ..
            }) => {
                assert_eq!(3, edit_query.len());
                assert!(matches!(
                    edit_query[0],
                    EditQuery::Query(ListQuery::Query(..))
                ));
                assert!(matches!(edit_query[1], EditQuery::NewAnonimous));
                assert!(matches!(
                    edit_query[2],
                    EditQuery::Query(ListQuery::Pattern(..))
                ));
                assert_eq!(
                    content,
                    vec!["x".to_owned(), "y".to_owned(), "z".to_owned()]
                );
            }
            _ => {
                panic!("{:?} should be edit...", args);
            }
        }
    }
    #[test]
    fn test_external_run_tags() {
        let args = build_args("-s test --dummy -r 42 =script -a --");
        assert!(is_args_eq(
            &args,
            &build_args("-s test run --dummy -r 42 =script -a --")
        ));
        assert_eq!(args.root_args.select, vec!["test".parse().unwrap()]);
        assert_eq!(args.root_args.all, false);
        match args.subcmd {
            Some(Subs::Run {
                dummy: true,
                previous: None,
                error_no_previous: false,
                repeat: Some(42),
                dir: None,
                no_caution: false,
                caution: false,
                script_query,
                args,
            }) => {
                assert_eq!(script_query, "=script".parse().unwrap());
                assert_eq!(args, vec!["-a", "--"]);
            }
            _ => {
                panic!("{:?} should be run...", args);
            }
        }

        let args = build_args("-s test --dump-args tags -- --name myname +mytag");
        assert!(is_args_eq(
            &args,
            &build_args("-s test --dump-args tags set --name myname +mytag")
        ));
        assert_eq!(args.root_args.select, vec!["test".parse().unwrap()]);
        assert_eq!(args.root_args.all, false);
        assert!(args.root_args.dump_args);
        match args.subcmd {
            Some(Subs::Tags {
                subcmd: Some(Tags::Set { name, content }),
            }) => {
                assert_eq!(name, Some("myname".to_owned()));
                assert_eq!(content, "+mytag".parse().unwrap());
            }
            _ => {
                panic!("{:?} should be tags...", args);
            }
        }

        assert!(is_args_eq(
            &build_args("--humble"),
            &build_args("--humble edit -")
        ));
    }
    #[test]
    fn test_disable_help() {
        let help_v = vec!["--help".to_owned()];
        let args = build_args("run =script --help");
        match args.subcmd {
            Some(Subs::Run {
                script_query, args, ..
            }) => {
                assert_eq!(script_query, "=script".parse().unwrap());
                assert_eq!(args, help_v);
            }
            _ => {
                panic!("{:?} should be run...", args);
            }
        }

        let args = build_args("alias a --help");
        match args.subcmd {
            Some(Subs::Alias { before, after, .. }) => {
                assert_eq!(before, Some("a".to_owned()));
                assert_eq!(after, help_v);
            }
            _ => {
                panic!("{:?} should be alias...", args);
            }
        }

        let args = build_args("history amend 42 --env A=1 --env B=2 --help");
        match args.subcmd {
            Some(Subs::History {
                subcmd:
                    History::Amend {
                        event_id,
                        args,
                        no_env,
                        env,
                    },
            }) => {
                assert_eq!(event_id, 42);
                assert_eq!(args, help_v);
                assert_eq!(no_env, false);
                assert_eq!(env, vec!["A=1".parse().unwrap(), "B=2".parse().unwrap()]);
            }
            _ => {
                panic!("{:?} should be history amend...", args);
            }
        }
    }
    #[test]
    fn test_allow_hyphen() {
        assert!(!is_args_eq(
            &build_args("alias a -u"),
            &build_args("alias a -- -u")
        ));
        assert!(is_args_eq(
            &build_args("alias a b -u"),
            &build_args("alias a -- b -u")
        ));

        assert!(!is_args_eq(
            &build_args("history amend 0 --no-env"),
            &build_args("history amend 0 -- --no-env"),
        ));
        assert!(is_args_eq(
            &build_args("history amend 0 b --no-env"),
            &build_args("history amend 0 -- b --no-env"),
        ));
    }

    #[test]
    fn test_run_trailing_args() {
        fn extract_arg(s: &str) -> (ScriptQuery, Vec<String>) {
            let arg = build_args(s);
            match arg.subcmd {
                Some(Subs::Run {
                    script_query, args, ..
                }) => (script_query, args),
                _ => {
                    panic!("{:?} should be run...", s);
                }
            }
        }

        let (s, a) = extract_arg("run x --repeat 1");
        assert_eq!(s.to_string(), "x");
        assert_eq!(&a, &["--repeat", "1"]);

        let (s, a) = extract_arg("run x -- --repeat 1");
        assert_eq!(s.to_string(), "x");
        assert_eq!(&a, &["--", "--repeat", "1"]);

        let (s, a) = extract_arg("run x -- --repeat 1 --");
        assert_eq!(s.to_string(), "x");
        assert_eq!(&a, &["--", "--repeat", "1", "--"]);

        let arg = build_args("run x -- --repeat 1 --");
        assert!(is_args_eq(&arg, &build_args("-- x -- --repeat 1 --")));
        assert!(is_args_eq(&arg, &build_args("x -- --repeat 1 --")));
    }

    #[test]
    fn test_help_version() {
        // c20f2e34a006f965db9ef374e30416e99db7b689 弄壞了 `hs -V` 和 `hs --help`
        assert!(is_args_eq(&build_args("-p"), &build_args("run -p")));

        let kind = try_build_args("--help").unwrap_err().kind();
        assert_eq!(ClapErrorKind::DisplayHelp, kind);
        let kind = try_build_args("-V").unwrap_err().kind();
        assert_eq!(ClapErrorKind::DisplayVersion, kind);
        let kind = try_build_args("--xyz").unwrap_err().kind();
        assert_eq!(ClapErrorKind::UnknownArgument, kind);
    }
}
