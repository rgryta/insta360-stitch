//! The GPU code that the denoise and the photo stitch share (feature `gpu`).

/// Why there is no GPU.
#[derive(Debug)]
pub(crate) enum Fail {
    /// There is no GPU that can do it (no adapter, a software adapter, or limits that are too low).
    Unavailable(String),
    /// The setup of a GPU failed (the device or the shader).
    Failed(String),
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Unavailable(reason) => f.write_str(reason),
            Fail::Failed(reason) => write!(f, "the setup of the GPU failed: {reason}"),
        }
    }
}

/// The adapter of the fastest GPU. A GPU that is a processor (a software adapter) is used only if `software`.
pub(crate) fn adapter(software: bool) -> Result<(wgpu::Adapter, wgpu::AdapterInfo), Fail> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|e| Fail::Unavailable(format!("no GPU adapter: {e}")))?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu && !software {
        return Err(Fail::Unavailable(format!(
            "the adapter {} is a software adapter",
            info.name
        )));
    }
    Ok((adapter, info))
}

/// The error scopes of a GPU setup. wgpu panics for an error that no scope catches, and a failed allocation is an
/// out-of-memory error, not a validation error: the setup catches both and then uses the processor.
pub(crate) struct Scopes {
    // The fields drop in this order, the reverse of the push order: wgpu panics for another order.
    validation: wgpu::ErrorScopeGuard,
    memory: wgpu::ErrorScopeGuard,
}

impl Scopes {
    pub(crate) fn push(device: &wgpu::Device) -> Scopes {
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        Scopes { memory, validation }
    }

    /// The first error of the setup, if any.
    pub(crate) fn pop(self) -> Option<wgpu::Error> {
        let validation = pollster::block_on(self.validation.pop());
        let memory = pollster::block_on(self.memory.pop());
        validation.or(memory)
    }
}

/// Waits for the GPU. wgpu 30 gives an error only for a timeout: for a lost device (a driver reset on Vulkan) it
/// panics. The panic becomes an error of the call.
pub(crate) fn wait(device: &wgpu::Device, poll: wgpu::PollType) -> std::io::Result<()> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| device.poll(poll))) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(lost(&e)),
        Err(panic) => {
            let text = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("wgpu panicked");
            Err(lost(&text))
        }
    }
}

/// The error of a GPU that stopped during a call (driver reset, eGPU removed): an error of the call, not a panic of
/// the process.
pub(crate) fn lost(e: &dyn std::fmt::Display) -> std::io::Error {
    std::io::Error::other(format!("the GPU stopped: {e}"))
}
