use cpclib_common::clap::Parser;
use cpclib_imgconverter::{Cpc2ImgArgs, process_cpc2img};

fn main() -> Result<(), String> {
    process_cpc2img(&Cpc2ImgArgs::parse()).map_err(|e| e.to_string())
}
