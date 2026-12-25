use schema::{
    backend_config::BackendConfig,
    instance::{InstanceConfiguration, InstanceJvmFlagsConfiguration, is_default_linux_wrapper_configuration},
};

pub fn apply_global_launch_defaults(instance: &mut InstanceConfiguration, global: &BackendConfig) {
    let instance_memory_enabled = instance.memory.as_ref().is_some_and(|memory| memory.enabled);
    if !instance_memory_enabled {
        if let Some(memory) = &global.memory
            && memory.enabled
        {
            instance.memory = Some(*memory);
        }
    }

    let instance_binary_enabled = instance.jvm_binary.as_ref().is_some_and(|binary| binary.enabled);
    if !instance_binary_enabled {
        if let Some(jvm_binary) = &global.jvm_binary
            && jvm_binary.enabled
        {
            instance.jvm_binary = Some(jvm_binary.clone());
        }
    }

    let options = &global.launch_options;
    instance.sandbox |= options.sandbox;
    if instance.wrapper_command.as_ref().is_none_or(|wrapper| !wrapper.enabled)
        && let Some(wrapper) = &options.wrapper_command
        && wrapper.enabled
    {
        instance.wrapper_command = Some(wrapper.clone());
    }
    if is_default_linux_wrapper_configuration(&instance.linux_wrapper) && options.linux_wrapper.is_some() {
        instance.linux_wrapper = options.linux_wrapper;
    }

    let global_flags = global
        .jvm_flags
        .as_ref()
        .filter(|flags| flags.enabled && !flags.flags.trim_ascii().is_empty());
    let instance_flags = instance
        .jvm_flags
        .as_ref()
        .filter(|flags| flags.enabled && !flags.flags.trim_ascii().is_empty());

    match (global_flags, instance_flags) {
        (Some(global), Some(instance_flags)) => {
            instance.jvm_flags = Some(InstanceJvmFlagsConfiguration {
                enabled: true,
                flags: format!("{} {}", global.flags, instance_flags.flags).into(),
            });
        },
        (Some(global), None) => {
            instance.jvm_flags = Some(global.clone());
        },
        _ => {},
    }
}
#[cfg(test)]
mod tests {
    use schema::{
        backend_config::LaunchOptions,
        instance::{InstanceLinuxWrapperConfiguration, InstanceWrapperCommandConfiguration},
        loader::Loader,
    };

    use super::*;

    #[test]
    fn options_for_every_instance() {
        let wrapper = |enabled, flags: &str| {
            Some(InstanceWrapperCommandConfiguration {
                enabled,
                flags: flags.into(),
            })
        };
        let global = BackendConfig {
            launch_options: LaunchOptions {
                sandbox: true,
                wrapper_command: wrapper(true, "global"),
                linux_wrapper: Some(InstanceLinuxWrapperConfiguration {
                    use_gamemode: true,
                    ..Default::default()
                }),
            },
            ..Default::default()
        };
        // It's saved with the other settings, and nothing is saved for the defaults.
        let global: BackendConfig = serde_json::from_str(&serde_json::to_string(&global).unwrap()).unwrap();
        assert!(!serde_json::to_string(&BackendConfig::default()).unwrap().contains("sandbox"));

        let mut plain = InstanceConfiguration::new("1.21".into(), Loader::Fabric);
        plain.sandbox = false;
        plain.wrapper_command = wrapper(false, "old");
        let mut own = plain.clone();
        own.wrapper_command = wrapper(true, "own");
        own.linux_wrapper = Some(InstanceLinuxWrapperConfiguration {
            use_mangohud: true,
            ..Default::default()
        });

        let mut unchanged = plain.clone();
        apply_global_launch_defaults(&mut unchanged, &BackendConfig::default());
        assert!(!unchanged.sandbox && !unchanged.wrapper_command.unwrap().enabled);

        apply_global_launch_defaults(&mut plain, &global);
        assert!(plain.sandbox && plain.linux_wrapper.unwrap().use_gamemode);
        assert_eq!(&*plain.wrapper_command.unwrap().flags, "global");

        apply_global_launch_defaults(&mut own, &global);
        assert!(own.sandbox && !own.linux_wrapper.unwrap().use_gamemode);
        assert_eq!(&*own.wrapper_command.unwrap().flags, "own");
    }
}
