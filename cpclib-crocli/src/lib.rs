//! `crocli`: makes, shows and takes apart CRO files, the containers of ROMs.

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use cpclib_amsdos::split_header;
use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::event::EventObserver;
use cpclib_common::{clap_parse_any_positive_number, utf8pathbuf_value_parser};
use cpclib_cpr::Cpr;
use cpclib_cro::{Cro, Group, Machines, PAGE, Rom, RomKind};

/// Command line tool for the CRO files, the containers of ROMs of the Amstrad CPC
#[derive(Parser, Debug)]
#[command(name = "crocli", version)]
pub struct CroCliArgs {
    #[command(subcommand)]
    pub command: CroCommand
}

#[derive(Subcommand, Debug)]
pub enum CroCommand {
    /// Show the groups of a CRO, their ROMs, and what is wrong in them
    Info(InfoArgs),
    /// Add ROMs, cartridges (.cpr) or the groups of other CRO files to a CRO, made when it does not exist
    Add(AddArgs),
    /// Change what a group says of itself
    Set(SetArgs),
    /// Remove a group, or some of its ROMs
    Remove(RemoveArgs),
    /// Write the ROMs of a CRO in a folder, or one of its groups as a .cpr or a .cro file
    Extract(ExtractArgs)
}

#[derive(Args, Debug)]
pub struct InfoArgs {
    /// The CRO file
    #[arg(value_name = "CRO", value_parser = |p: &str| utf8pathbuf_value_parser(true)(p))]
    pub cro: Utf8PathBuf
}

#[derive(Args, Debug)]
pub struct AddArgs {
    /// The CRO file
    #[arg(value_name = "CRO", value_parser = |p: &str| utf8pathbuf_value_parser(false)(p))]
    pub cro: Utf8PathBuf,

    /// ROM files (without or with their AMSDOS header), .cpr or .cro files
    #[arg(value_name = "FILES", required = true, value_parser = |p: &str| utf8pathbuf_value_parser(true)(p))]
    pub files: Vec<Utf8PathBuf>,

    /// The number of the group (ROMs: 0 unless told, made when there is none; .cpr and .cro: the first number free)
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub group: Option<u32>,

    /// What the ROM files are
    #[arg(long, value_enum, default_value_t = Kind::Bankable)]
    pub kind: Kind,

    /// The number the CPC selects the first ROM file by; the next ones follow
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub logical: Option<u32>,

    /// The page of the first ROM file, the first one free unless told; the next ones follow
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub page: Option<u32>,

    /// The name of the ROM, that of its file unless told
    #[arg(long)]
    pub name: Option<String>,

    /// The label of the group; given as many times as there are files, that of each
    #[arg(long)]
    pub label: Vec<String>,

    #[command(flatten)]
    pub described: Described
}

#[derive(Args, Debug)]
pub struct SetArgs {
    /// The CRO file
    #[arg(value_name = "CRO", value_parser = |p: &str| utf8pathbuf_value_parser(true)(p))]
    pub cro: Utf8PathBuf,

    /// The number of the group
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub group: u32,

    /// The new number of the group
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub number: Option<u32>,

    /// The label of the group
    #[arg(long)]
    pub label: Option<String>,

    #[command(flatten)]
    pub described: Described
}

#[derive(Args, Debug)]
pub struct RemoveArgs {
    /// The CRO file
    #[arg(value_name = "CRO", value_parser = |p: &str| utf8pathbuf_value_parser(true)(p))]
    pub cro: Utf8PathBuf,

    /// The number of the group
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub group: u32,

    /// The pages of the ROMs to remove, instead of the whole group
    #[arg(long, value_delimiter = ',', value_parser = clap_parse_any_positive_number)]
    pub page: Vec<u32>
}

#[derive(Args, Debug)]
pub struct ExtractArgs {
    /// The CRO file
    #[arg(value_name = "CRO", value_parser = |p: &str| utf8pathbuf_value_parser(true)(p))]
    pub cro: Utf8PathBuf,

    /// The folder, the .cpr or the .cro file
    #[arg(value_name = "OUTPUT", value_parser = |p: &str| utf8pathbuf_value_parser(false)(p))]
    pub output: Utf8PathBuf,

    /// The number of the group (folder: every group unless told; file: the only one, unless told)
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub group: Option<u32>
}

/// What a group says of itself, with its label.
#[derive(Args, Debug)]
pub struct Described {
    /// The mask of the addresses read in the group
    #[arg(long, value_parser = clap_parse_any_positive_number)]
    pub mask: Option<u32>,

    /// The machines the group is meant for, separated by commas: 464, 664, 6128, 464+, 6128+, GX4000
    #[arg(long, value_parser = |machines: &str| machines.parse::<Machines>())]
    pub machines: Option<Machines>
}

/// What a ROM file is.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Low,
    High,
    Bankable,
    Mf2
}

impl From<Kind> for RomKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Low => Self::Low,
            Kind::High => Self::High,
            Kind::Bankable => Self::Bankable,
            Kind::Mf2 => Self::Multiface2
        }
    }
}

/// Build the clap Command for crocli
pub fn build_command() -> clap::Command {
    CroCliArgs::command()
}

/// Run crocli with the provided arguments
pub fn run<O: EventObserver>(args: &CroCliArgs, o: &O) -> Result<(), String> {
    match &args.command {
        CroCommand::Info(args) => {
            info(&File::open(&args.cro)?.cro, o);
            Ok(())
        },
        CroCommand::Add(args) => add(args, o),
        CroCommand::Set(args) => set(args),
        CroCommand::Remove(args) => remove(args),
        CroCommand::Extract(args) => extract(args, o)
    }
}

/// A CRO and where it is.
struct File {
    path: Utf8PathBuf,
    cro: Cro
}

impl File {
    fn open(path: &Utf8Path) -> Result<Self, String> {
        Ok(Self {
            path: path.to_owned(),
            cro: Cro::load(path).map_err(|e| format!("{path}: {e}"))?
        })
    }

    fn save(&self) -> Result<(), String> {
        self.cro.save(&self.path).map_err(|e| e.to_string())
    }
}

fn read(path: &Utf8Path) -> Result<Vec<u8>, String> {
    fs_err::read(path).map_err(|e| e.to_string())
}

fn write(path: &Utf8Path, data: &[u8]) -> Result<(), String> {
    fs_err::write(path, data).map_err(|e| e.to_string())
}

fn group_mut(cro: &mut Cro, number: u32) -> Result<&mut Group, String> {
    cro.group_mut(number)
        .ok_or_else(|| format!("no group {number}"))
}

/// Writes the page of each ROM of `group`: that of those which have none is their rank, which is
/// about to change.
fn settle(group: &mut Group) {
    let pages: Vec<u32> = group.placed().map(|(page, _)| page).collect();
    for (rom, page) in group.roms.iter_mut().zip(pages) {
        rom.physical = Some(page);
    }
}

fn describe(group: &mut Group, label: Option<&String>, described: &Described) {
    if let Some(label) = label {
        group.label = label.clone();
    }
    group.mask = described.mask.unwrap_or(group.mask);
    group.machines = described.machines.unwrap_or(group.machines);
}

fn info(cro: &Cro, o: &impl EventObserver) {
    o.emit_stdout(cro.to_string().trim_end());
    for (group, problem) in cro.problems() {
        o.emit_stderr(&format!("Group {group}: {problem}"));
    }
}

fn set(args: &SetArgs) -> Result<(), String> {
    let mut file = File::open(&args.cro)?;
    let number = args.number.unwrap_or(args.group);
    if number != args.group && file.cro.group(number).is_some() {
        return Err("another group has the new number".to_owned());
    }
    let group = group_mut(&mut file.cro, args.group)?;
    describe(group, args.label.as_ref(), &args.described);
    group.number = number;
    file.save()
}

fn remove(args: &RemoveArgs) -> Result<(), String> {
    let mut file = File::open(&args.cro)?;
    let alone = file.cro.groups.len() == 1;
    let group = group_mut(&mut file.cro, args.group)?;
    if args.page.is_empty() {
        if alone {
            return Err("a CRO has one group at least".to_owned());
        }
        file.cro.groups.retain(|group| group.number != args.group);
        return file.save();
    }
    for page in &args.page {
        let rank = group
            .placed()
            .position(|(placed, _)| placed == *page)
            .ok_or_else(|| format!("no ROM in page {page} of group {}", args.group))?;
        settle(group);
        group.roms.remove(rank);
    }
    file.save()
}

fn add(args: &AddArgs, o: &impl EventObserver) -> Result<(), String> {
    let mut file = match args.cro.exists() {
        true => File::open(&args.cro)?,
        false => {
            File {
                path: args.cro.clone(),
                cro: Cro::default()
            }
        },
    };
    // (the first ROM file only has the numbers told: the next ones follow)
    let mut logical = args.logical;
    let mut page = args.page;
    let kind = RomKind::from(args.kind);

    if args.label.len() > 1 && args.label.len() != args.files.len() {
        return Err(format!(
            "{} labels for {} files: one for all, or one each",
            args.label.len(),
            args.files.len()
        ));
    }
    for (rank, path) in args.files.iter().enumerate() {
        let label = args.label.get(rank).or(args.label.first());
        let data = read(path)?;
        let name = path.file_stem().unwrap_or_default();
        let wrong = |e: String| format!("{path}: {e}");
        let groups = match path.extension().unwrap_or_default().to_lowercase().as_str() {
            "cpr" => {
                vec![Group::from_cpr(
                    0,
                    name,
                    &Cpr::from_buffer(data).map_err(wrong)?
                )]
            },
            "cro" => Cro::from_buffer(&data).map_err(wrong)?.groups,
            _ => {
                let data: Vec<u8> = split_header(data).0.into();
                if data.is_empty() {
                    return Err(wrong("no ROM in it".to_owned()));
                }
                let number = args.group.unwrap_or(0);
                if file.cro.group(number).is_none() {
                    file.cro.groups.push(Group::new(number, ""));
                }
                let group = file.cro.group_mut(number).expect("a group");
                describe(group, label, &args.described);
                let name = args.name.as_deref().unwrap_or(name);
                for data in data.chunks(PAGE) {
                    let at = page.unwrap_or(group.span() as u32);
                    let chosen = logical.unwrap_or(match kind {
                        RomKind::Bankable => Group::logical_of_page(at),
                        _ => 0
                    });
                    group
                        .roms
                        .push(Rom::new(kind, chosen, at, name, data.to_vec()));
                    page = page.map(|page| page + 1);
                    logical = logical.map(|logical| logical + 1);
                }
                continue;
            }
        };
        for mut group in groups {
            group.number = match args.group {
                Some(number) if file.cro.group(number).is_some() => {
                    return Err(format!("there is a group {number} already"));
                },
                Some(number) => number,
                None if file.cro.group(group.number).is_some() => file.cro.free_number(),
                None => group.number
            };
            describe(&mut group, label, &args.described);
            file.cro.groups.push(group);
        }
    }
    for (group, problem) in file.cro.problems() {
        o.emit_stderr(&format!("Group {group}: {problem}"));
    }
    file.save()
}

fn extract(args: &ExtractArgs, o: &impl EventObserver) -> Result<(), String> {
    let cro = &File::open(&args.cro)?.cro;
    let output = &args.output;
    let groups: Vec<&Group> = match args.group {
        Some(number) => {
            vec![
                cro.group(number)
                    .ok_or_else(|| format!("no group {number}"))?,
            ]
        },
        None => cro.groups.iter().collect()
    };
    let only = || {
        match groups[..] {
            [group] => Ok(group),
            _ => {
                Err(format!(
                    "{} groups: say which one with --group",
                    groups.len()
                ))
            },
        }
    };
    match output
        .extension()
        .unwrap_or_default()
        .to_lowercase()
        .as_str()
    {
        "cpr" => only()?.to_cpr()?.save(output).map_err(|e| e.to_string()),
        "cro" => {
            let cro = Cro::from(vec![only()?.clone()]);
            cro.save(output).map_err(|e| e.to_string())
        },
        _ => {
            fs_err::create_dir_all(output).map_err(|e| e.to_string())?;
            for group in groups {
                for (rank, (page, rom)) in group.placed().enumerate() {
                    let path = output.join(file_name(group, rank, page, rom));
                    write(&path, &rom.data)?;
                    o.emit_stdout(path.as_str());
                }
            }
            Ok(())
        }
    }
}

/// The name of the file of a ROM: its group, its page, its name. The name comes from the CRO: only
/// what is harmless in the name of a file is kept.
fn file_name(group: &Group, rank: usize, page: u32, rom: &Rom) -> String {
    let name: String = rom
        .name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_[]".contains(c) {
                c
            }
            else {
                '_'
            }
        })
        .collect();
    // (two ROMs of the same page: a wrong file, or a list to choose from)
    let twice = group.placed().take(rank).any(|(other, _)| other == page);
    let twice = if twice {
        format!("_{rank}")
    }
    else {
        String::new()
    };
    let name = if name.is_empty() {
        name
    }
    else {
        format!("_{name}")
    };
    format!("G{:02}P{page:02}{twice}{name}.rom", group.number)
}
