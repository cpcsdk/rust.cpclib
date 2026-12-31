use cpclib_crocli::CroCliArgs;
use cpclib_runner::event::EventObserver;
#[allow(unused_imports)]
use cpclib_runner::runner::Runner;
use cpclib_runner::runner::exec::RunnerWithClapDerive;

use crate::task::CRO_CMDS;

// Using the macro to generate all the boilerplate
crate::define_clap_derive_runner! {
    o:
    CroCliRunner,
    CroCliArgs,
    CRO_CMDS[0],
    concat!("cpclib-crocli ", env!("CARGO_PKG_VERSION")),
    |cli, o| cpclib_crocli::run(&cli, o)
}

#[cfg(test)]
mod test {
    use cpclib_common::event::CapturingObserver;
    use cpclib_runner::runner::Runner;

    #[test]
    fn test_cro_help_and_version_flags_captured() {
        for (flag, told) in [
            ("--help", "extract"),
            ("--version", env!("CARGO_PKG_VERSION"))
        ] {
            let runner = super::CroCliRunner::default();
            let obs = CapturingObserver::new();
            assert!(
                runner.inner_run(&[flag], &obs).is_ok(),
                "{flag} should succeed"
            );
            let said = obs.stdout_joined();
            assert!(said.contains(told), "{flag}: {said}");
        }
    }

    #[test]
    fn test_cro_without_command_is_an_error() {
        let runner = super::CroCliRunner::default();
        assert!(
            runner
                .inner_run::<&str>(&[], &CapturingObserver::new())
                .is_err()
        );
    }
}
