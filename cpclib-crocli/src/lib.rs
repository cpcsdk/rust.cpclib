//! `crocli`: makes, shows and takes apart CRO files, the containers of ROMs.

use cpclib_amsdos::split_header;
use cpclib_common::camino::{Utf8Path, Utf8PathBuf};
use cpclib_common::clap::{Arg, ArgAction, ArgMatches, Command};
use cpclib_common::event::EventObserver;
use cpclib_common::{clap_parse_any_positive_number, utf8pathbuf_value_parser};
use cpclib_cpr::Cpr;
use cpclib_cro::{Cro, Group, Machines, PAGE, Rom, RomKind};

const KINDS: [(&str, RomKind); 4] = [
    ("low", RomKind::Low),
    ("high", RomKind::High),
    ("bankable", RomKind::Bankable),
    ("mf2", RomKind::Multiface2)
];

/// Build the clap Command for crocli
pub fn build_command() -> Command {
    let cro = |must_exist: bool| {
        Arg::new("CRO")
            .help("The CRO file")
            .required(true)
            .value_parser(move |p: &str| utf8pathbuf_value_parser(must_exist)(p))
    };
    let number = |id: &'static str, long: &'static str, help: &'static str| {
        Arg::new(id)
            .long(long)
            .help(help)
            .value_parser(clap_parse_any_positive_number)
    };
    let group = || number("GROUP", "group", "The number of the group");
    // what a group says of itself
    let described = |command: Command| {
        command
            .arg(Arg::new("LABEL").long("label").help("The label of the group"))
            .arg(number("MASK", "mask", "The mask of the addresses read in the group"))
            .arg(
                Arg::new("MACHINES")
                    .long("machines")
                    .help("The machines the group is meant for, separated by commas: 464, 664, 6128, 464+, 6128+, GX4000")
                    .value_parser(|machines: &str| machines.parse::<Machines>())
            )
    };
    let lz4 = || {
        Arg::new("LZ4")
            .long("lz4")
            .help("Compress the file (one that is compressed stays so)")
            .action(ArgAction::SetTrue)
    };

    Command::new("crocli")
        .about("Command line tool for the CRO files, the containers of ROMs of the Amstrad CPC")
        .version(env!("CARGO_PKG_VERSION"))
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("info")
                .about("Show the groups of a CRO, their ROMs, and what is wrong in them")
                .arg(cro(true))
        )
        .subcommand(
            described(
                Command::new("add")
                    .about("Add ROMs, cartridges (.cpr) or the groups of other CRO files to a CRO, made when it does not exist")
                    .arg(cro(false))
                    .arg(
                        Arg::new("FILES")
                            .help("ROM files (without or with their AMSDOS header), .cpr or .cro files")
                            .required(true)
                            .num_args(1..)
                            .value_parser(|p: &str| utf8pathbuf_value_parser(true)(p))
                    )
                    .arg(group().help(
                        "The number of the group (ROMs: 0 unless told, made when there is none; .cpr and .cro: the first number free)"
                    ))
                    .arg(
                        Arg::new("KIND")
                            .long("kind")
                            .help("What the ROM files are")
                            .value_parser(KINDS.map(|(name, _)| name))
                            .default_value("bankable")
                    )
                    .arg(number(
                        "LOGICAL",
                        "logical",
                        "The number the CPC selects the first ROM file by; the next ones follow"
                    ))
                    .arg(number(
                        "PAGE",
                        "page",
                        "The page of the first ROM file, the first one free unless told; the next ones follow"
                    ))
                    .arg(
                        Arg::new("NAME")
                            .long("name")
                            .help("The name of the ROM, that of its file unless told")
                    )
            )
            .arg(lz4())
        )
        .subcommand(
            described(
                Command::new("set")
                    .about("Change what a group says of itself")
                    .arg(cro(true))
                    .arg(group().required(true))
                    .arg(number("NUMBER", "number", "The new number of the group"))
            )
            .arg(lz4())
        )
        .subcommand(
            Command::new("remove")
                .about("Remove a group, or some of its ROMs")
                .arg(cro(true))
                .arg(group().required(true))
                .arg(
                    number("PAGE", "page", "The pages of the ROMs to remove, instead of the whole group")
                        .action(ArgAction::Append)
                        .value_delimiter(',')
                )
                .arg(lz4())
        )
        .subcommand(
            Command::new("extract")
                .about("Write the ROMs of a CRO in a folder, or one of its groups as a .cpr or a .cro file")
                .arg(cro(true))
                .arg(
                    Arg::new("OUTPUT")
                        .help("The folder, the .cpr or the .cro file")
                        .required(true)
                        .value_parser(|p: &str| utf8pathbuf_value_parser(false)(p))
                )
                .arg(group().help(
                    "The number of the group (folder: every group unless told; file: the only one, unless told)"
                ))
        )
        .subcommand(
            Command::new("pack")
                .about("Compress a CRO (LZ4 frame)")
                .arg(cro(true))
                .arg(output())
        )
        .subcommand(
            Command::new("unpack")
                .about("Uncompress a CRO")
                .arg(cro(true))
                .arg(output())
        )
}

fn output() -> Arg {
    Arg::new("OUTPUT")
        .help("The file to write, the CRO itself unless told")
        .value_parser(|p: &str| utf8pathbuf_value_parser(false)(p))
}

/// Runs the command `args` is about.
pub fn run(args: &ArgMatches, o: &dyn EventObserver) -> Result<(), String> {
    let (command, args) = args.subcommand().ok_or("no command")?;
    let path = args.get_one::<Utf8PathBuf>("CRO").expect("required");
    match command {
        "info" => info(&File::open(path)?.cro, o),
        "add" => add(path, args, o)?,
        "set" => {
            let mut file = File::open(path)?;
            let number = wanted(args).expect("required");
            let renumbered = args.get_one::<u32>("NUMBER").copied();
            if renumbered.is_some_and(|new| new != number && file.cro.group(new).is_some()) {
                return Err("another group has the new number".to_owned());
            }
            let group = group_mut(&mut file.cro, number)?;
            describe(group, args);
            group.number = renumbered.unwrap_or(number);
            file.save(args)?;
        },
        "remove" => {
            let mut file = File::open(path)?;
            let number = wanted(args).expect("required");
            let group = group_mut(&mut file.cro, number)?;
            match args.get_many::<u32>("PAGE") {
                Some(pages) => {
                    for page in pages {
                        let rank = group
                            .placed()
                            .position(|(placed, _)| placed == *page)
                            .ok_or_else(|| format!("no ROM in page {page} of group {number}"))?;
                        settle(group);
                        group.roms.remove(rank);
                    }
                },
                None if file.cro.groups.len() == 1 => {
                    return Err("a CRO has one group at least".to_owned());
                },
                None => file.cro.groups.retain(|group| group.number != number)
            }
            file.save(args)?;
        },
        "extract" => extract(&File::open(path)?.cro, args, o)?,
        "pack" | "unpack" => {
            let mut file = File::open(path)?;
            file.compressed = command == "pack";
            if let Some(output) = args.get_one::<Utf8PathBuf>("OUTPUT") {
                file.path = output.clone();
            }
            file.write()?;
        },
        _ => unreachable!("clap knows the commands")
    }
    Ok(())
}

/// A CRO and where it is.
struct File {
    path: Utf8PathBuf,
    cro: Cro,
    compressed: bool
}

impl File {
    fn open(path: &Utf8Path) -> Result<Self, String> {
        let data = read(path)?;
        Ok(Self {
            path: path.to_owned(),
            cro: Cro::from_buffer(&data).map_err(|e| format!("{path}: {e}"))?,
            compressed: !Cro::is_cro(&data)
        })
    }

    fn save(mut self, args: &ArgMatches) -> Result<(), String> {
        self.compressed |= args.get_flag("LZ4");
        self.write()
    }

    fn write(&self) -> Result<(), String> {
        let data = match self.compressed {
            true => self.cro.to_compressed_bytes(),
            false => self.cro.to_bytes()
        };
        write(&self.path, &data)
    }
}

fn read(path: &Utf8Path) -> Result<Vec<u8>, String> {
    fs_err::read(path).map_err(|e| e.to_string())
}

fn write(path: &Utf8Path, data: &[u8]) -> Result<(), String> {
    fs_err::write(path, data).map_err(|e| e.to_string())
}

fn wanted(args: &ArgMatches) -> Option<u32> {
    args.get_one::<u32>("GROUP").copied()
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

fn describe(group: &mut Group, args: &ArgMatches) {
    if let Some(label) = args.get_one::<String>("LABEL") {
        group.label = label.clone();
    }
    if let Some(mask) = args.get_one::<u32>("MASK") {
        group.mask = *mask;
    }
    if let Some(machines) = args.get_one::<Machines>("MACHINES") {
        group.machines = *machines;
    }
}

fn info(cro: &Cro, o: &dyn EventObserver) {
    o.emit_stdout(&cro.to_string());
    for (group, problem) in cro.problems() {
        o.emit_stderr(&format!("Group {group}: {problem}\n"));
    }
}

fn add(path: &Utf8Path, args: &ArgMatches, o: &dyn EventObserver) -> Result<(), String> {
    let mut file = match path.exists() {
        true => File::open(path)?,
        false => {
            File {
                path: path.to_owned(),
                cro: Cro::default(),
                compressed: false
            }
        },
    };
    // (the first ROM file only has the numbers told: the next ones follow)
    let mut logical = args.get_one::<u32>("LOGICAL").copied();
    let mut page = args.get_one::<u32>("PAGE").copied();
    let kind = args.get_one::<String>("KIND").expect("a default value");
    let kind = KINDS
        .iter()
        .find(|(name, _)| name == kind)
        .expect("checked")
        .1;

    for path in args.get_many::<Utf8PathBuf>("FILES").expect("required") {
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
                let number = wanted(args).unwrap_or(0);
                if file.cro.group(number).is_none() {
                    file.cro.groups.push(Group::new(number, ""));
                }
                let group = file.cro.group_mut(number).expect("a group");
                describe(group, args);
                let name = args.get_one::<String>("NAME").map_or(name, String::as_str);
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
            group.number = match wanted(args) {
                Some(number) if file.cro.group(number).is_some() => {
                    return Err(format!("there is a group {number} already"));
                },
                Some(number) => number,
                None if file.cro.group(group.number).is_some() => file.cro.free_number(),
                None => group.number
            };
            describe(&mut group, args);
            file.cro.groups.push(group);
        }
    }
    for (group, problem) in file.cro.problems() {
        o.emit_stderr(&format!("Group {group}: {problem}\n"));
    }
    file.save(args)
}

fn extract(cro: &Cro, args: &ArgMatches, o: &dyn EventObserver) -> Result<(), String> {
    let output = args.get_one::<Utf8PathBuf>("OUTPUT").expect("required");
    let groups: Vec<&Group> = match wanted(args) {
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
                    o.emit_stdout(&format!("{path}\n"));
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
