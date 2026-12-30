use clap::Args;

#[derive(Debug, PartialEq, Eq, Args)]
#[command(next_help_heading = "NetworkPolicy Options")]
pub struct NetworkPolicyOptions {
    /// Create NetworkPolicies for stacklets that don't set `networkPolicies.enabled`.
    ///
    /// A stacklet that sets `networkPolicies.enabled` takes precedence. Defaults to `false`.
    #[arg(long, env)]
    pub network_policies_operator_default: bool,
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::NetworkPolicyOptions;

    #[derive(Debug, Parser)]
    struct TestArguments {
        #[command(flatten)]
        network_policies: NetworkPolicyOptions,
    }

    #[test]
    fn opt_in_without_the_flag() {
        let arguments =
            TestArguments::try_parse_from(["operator"]).expect("no arguments should be valid");

        assert!(!arguments.network_policies.network_policies_operator_default);
    }

    #[test]
    fn default_on_with_the_flag() {
        let arguments =
            TestArguments::try_parse_from(["operator", "--network-policies-operator-default"])
                .expect("the flag should be valid");

        assert!(arguments.network_policies.network_policies_operator_default);
    }

    /// The Helm charts set the environment variable, so its name is part of the interface.
    ///
    /// Its value is not tested. 
    #[test]
    fn environment_variable_name() {
        let command = TestArguments::command();
        let argument = command
            .get_arguments()
            .find(|argument| argument.get_id() == "network_policies_operator_default")
            .expect("the argument should exist");

        assert_eq!(
            Some(std::ffi::OsStr::new("NETWORK_POLICIES_OPERATOR_DEFAULT")),
            argument.get_env()
        );
    }
}
