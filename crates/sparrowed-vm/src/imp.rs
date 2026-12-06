//! macOS implementation on top of `objc2-virtualization`.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSFileHandle, NSObject, NSObjectProtocol, NSString, NSURL,
};
use objc2_virtualization::{
    VZDirectorySharingDeviceConfiguration, VZDiskImageCachingMode,
    VZDiskImageStorageDeviceAttachment, VZDiskImageSynchronizationMode,
    VZFileHandleNetworkDeviceAttachment, VZFileHandleSerialPortAttachment,
    VZGenericPlatformConfiguration, VZLinuxBootLoader, VZLinuxRosettaAvailability,
    VZLinuxRosettaDirectoryShare, VZMACAddress, VZMultipleDirectoryShare, VZNetworkDevice,
    VZSharedDirectory, VZStorageDeviceConfiguration, VZVirtioBlockDeviceConfiguration,
    VZVirtioConsoleDeviceSerialPortConfiguration, VZVirtioEntropyDeviceConfiguration,
    VZVirtioFileSystemDeviceConfiguration, VZVirtioNetworkDeviceConfiguration,
    VZVirtioSocketConnection, VZVirtioSocketDevice, VZVirtioSocketDeviceConfiguration,
    VZVirtioTraditionalMemoryBalloonDeviceConfiguration, VZVirtualMachine,
    VZVirtualMachineConfiguration, VZVirtualMachineDelegate, VZVirtualMachineState,
};

use crate::console::{self, FatalSlot};
use crate::{VmError, VmEvent, VmSpec, VmState, ROSETTA_TAG, SHARES_TAG};

/// Holds an Objective-C object that must only be used on the VM queue.
struct OnQueue<T>(T);
// SAFETY: the wrapped VZ objects are only dereferenced inside closures that
// run on the VM's serial dispatch queue (see every `exec_*` call below), so
// they are never used from two threads at once. Retain/release (clone/drop)
// is thread-safe for Objective-C objects.
unsafe impl<T> Send for OnQueue<T> {}
// SAFETY: as above; shared references only escape into queue closures.
unsafe impl<T> Sync for OnQueue<T> {}
impl<T> OnQueue<T> {
    fn get(&self) -> &T {
        &self.0
    }
}

struct DelegateIvars {
    events: mpsc::Sender<VmEvent>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and we add no Drop impl.
    #[unsafe(super(NSObject))]
    #[name = "SparrowedVmDelegate"]
    #[ivars = DelegateIvars]
    struct VmDelegate;

    unsafe impl NSObjectProtocol for VmDelegate {}

    // SAFETY: method signatures match VZVirtualMachineDelegate.
    unsafe impl VZVirtualMachineDelegate for VmDelegate {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop(&self, _vm: &VZVirtualMachine) {
            let _ = self.ivars().events.send(VmEvent::GuestStopped);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn did_stop_with_error(&self, _vm: &VZVirtualMachine, error: &NSError) {
            let _ = self
                .ivars()
                .events
                .send(VmEvent::StoppedWithError(ns_error(error)));
        }

        #[unsafe(method(virtualMachine:networkDevice:attachmentWasDisconnectedWithError:))]
        fn net_disconnected(
            &self,
            _vm: &VZVirtualMachine,
            _dev: &VZNetworkDevice,
            error: &NSError,
        ) {
            let _ = self
                .ivars()
                .events
                .send(VmEvent::NetworkDisconnected(ns_error(error)));
        }
    }
);

impl VmDelegate {
    fn new(events: mpsc::Sender<VmEvent>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { events });
        // SAFETY: calling NSObject's designated initializer on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }
}

fn ns_error(e: &NSError) -> String {
    format!("{} ({} {})", e.localizedDescription(), e.domain(), e.code())
}

/// # Safety
/// `err` must be null or point to a valid `NSError` for the duration of the call.
unsafe fn ns_error_ptr(err: *mut NSError) -> Option<String> {
    if err.is_null() {
        None
    } else {
        // SAFETY: non-null and valid per the caller's contract.
        Some(ns_error(unsafe { &*err }))
    }
}

fn file_url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))
}

fn dup_cloexec(fd: RawFd) -> std::io::Result<OwnedFd> {
    // SAFETY: F_DUPFD_CLOEXEC only reads `fd`; on success the new descriptor
    // is exclusively ours.
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if new < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `new` is a freshly duplicated, owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

fn pipe_cloexec() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` has room for the two descriptors pipe() writes.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe() succeeded, so both descriptors are valid and owned by us.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&r, &w] {
        // SAFETY: valid descriptor; only sets the close-on-exec flag.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((r, w))
}

pub fn rosetta_installed() -> Option<bool> {
    // SAFETY: class method without preconditions.
    match unsafe { VZLinuxRosettaDirectoryShare::availability() } {
        VZLinuxRosettaAvailability::Installed => Some(true),
        VZLinuxRosettaAvailability::NotInstalled => Some(false),
        _ => None,
    }
}

/// A running (or stopped) virtual machine. Cheap to share behind an `Arc`.
pub struct Vm {
    queue: DispatchRetained<DispatchQueue>,
    vm: OnQueue<Retained<VZVirtualMachine>>,
    _delegate: OnQueue<Retained<VmDelegate>>,
    fatal: FatalSlot,
    started_at: Instant,
}

impl std::fmt::Debug for Vm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vm").finish_non_exhaustive()
    }
}

const START_TIMEOUT: Duration = Duration::from_secs(30);

impl Vm {
    /// Build the configuration, boot the VM and wait until the framework
    /// reports that it started (not that the guest is ready).
    pub fn start(spec: VmSpec, events: mpsc::Sender<VmEvent>) -> Result<Vm, VmError> {
        // SAFETY: class method without preconditions.
        if !unsafe { VZVirtualMachine::isSupported() } {
            return Err(VmError::Unsupported);
        }
        for p in [&spec.kernel, &spec.initramfs, &spec.root_disk]
            .into_iter()
            .chain(spec.data_disk.as_ref())
        {
            if !p.exists() {
                return Err(VmError::MissingFile(p.clone()));
            }
        }

        let (console_r, console_w) = pipe_cloexec()?;
        let fatal = FatalSlot::default();
        console::spawn_reader(console_r, &spec.console_log, fatal.clone())?;

        let config = build_config(spec, console_w)?;
        // SAFETY: `config` is a fully constructed configuration object.
        unsafe { config.validateWithError() }.map_err(|e| VmError::Config(ns_error(&e)))?;

        let queue = DispatchQueue::new("com.sparrowed.vm", DispatchQueueAttr::SERIAL);
        // SAFETY: valid configuration and a serial queue, as the API requires.
        let vm = unsafe {
            VZVirtualMachine::initWithConfiguration_queue(
                VZVirtualMachine::alloc(),
                &config,
                &queue,
            )
        };
        let delegate = VmDelegate::new(events);
        let this = Vm {
            queue,
            vm: OnQueue(vm),
            _delegate: OnQueue(delegate),
            fatal,
            started_at: Instant::now(),
        };

        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        {
            let vm = &this.vm;
            let del = &this._delegate;
            this.queue.exec_sync(move || {
                let vm = vm.get();
                let block = RcBlock::new(move |err: *mut NSError| {
                    // SAFETY: the framework passes null or a valid NSError.
                    let r = match unsafe { ns_error_ptr(err) } {
                        None => Ok(()),
                        Some(e) => Err(e),
                    };
                    let _ = tx.send(r);
                });
                // SAFETY: on the VM queue; the delegate outlives the VM
                // because `Vm` owns both.
                unsafe {
                    vm.setDelegate(Some(ProtocolObject::from_ref(&**del.get())));
                    vm.startWithCompletionHandler(&block);
                }
            });
        }
        match rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(this),
            Ok(Err(e)) => Err(VmError::Start(e)),
            Err(_) => {
                // Do not leave a half-started VM behind (it would keep the
                // data disk open): stop it before reporting the timeout.
                let _ = this.force_stop(Duration::from_secs(10));
                Err(VmError::Timeout(START_TIMEOUT))
            }
        }
    }

    /// Time since `start` returned the VM.
    pub fn age(&self) -> Duration {
        self.started_at.elapsed()
    }

    /// The last fatal message printed by the guest initramfs, if any.
    pub fn fatal_message(&self) -> Option<String> {
        self.fatal.lock().ok().and_then(|f| f.clone())
    }

    pub fn state(&self) -> VmState {
        let (tx, rx) = mpsc::channel();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            // SAFETY: on the VM queue.
            let _ = tx.send(unsafe { vm.get().state() });
        });
        match rx.recv() {
            Ok(VZVirtualMachineState::Stopped) => VmState::Stopped,
            Ok(VZVirtualMachineState::Running) => VmState::Running,
            Ok(VZVirtualMachineState::Paused) => VmState::Paused,
            Ok(VZVirtualMachineState::Error) => VmState::Error,
            Ok(VZVirtualMachineState::Starting) => VmState::Starting,
            Ok(VZVirtualMachineState::Pausing) => VmState::Pausing,
            Ok(VZVirtualMachineState::Resuming) => VmState::Resuming,
            Ok(VZVirtualMachineState::Stopping) => VmState::Stopping,
            Ok(other) => VmState::Other(other.0),
            Err(_) => VmState::Error,
        }
    }

    /// Open a vsock stream to `port` in the guest. Fails fast (tens of ms)
    /// when nothing listens there yet.
    pub fn connect(&self, port: u32, timeout: Duration) -> Result<OwnedFd, VmError> {
        let (tx, rx) = mpsc::channel::<Result<OwnedFd, String>>();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            // SAFETY: on the VM queue.
            let dev = unsafe { vm.get().socketDevices() }
                .firstObject()
                .and_then(|d| d.downcast::<VZVirtioSocketDevice>().ok());
            let Some(dev) = dev else {
                let _ = tx.send(Err("VM has no virtio socket device".into()));
                return;
            };
            let block = RcBlock::new(
                move |conn: *mut VZVirtioSocketConnection, err: *mut NSError| {
                    // SAFETY: the framework passes null or valid objects.
                    let r = if let Some(e) = unsafe { ns_error_ptr(err) } {
                        Err(e)
                    } else if conn.is_null() {
                        Err("no connection".into())
                    } else {
                        // The connection closes its descriptor when it is
                        // deallocated, so keep a duplicate.
                        // SAFETY: `conn` is a valid connection object.
                        let fd = unsafe { (*conn).fileDescriptor() };
                        dup_cloexec(fd).map_err(|e| e.to_string())
                    };
                    let _ = tx.send(r);
                },
            );
            // SAFETY: on the VM queue; the block is retained by the framework.
            unsafe { dev.connectToPort_completionHandler(port, &block) };
        });
        match rx.recv_timeout(timeout) {
            Ok(Ok(fd)) => Ok(fd),
            Ok(Err(msg)) => Err(VmError::Vsock { port, msg }),
            Err(_) => Err(VmError::Timeout(timeout)),
        }
    }

    /// Ask the guest to power off (like pressing the power button).
    pub fn request_stop(&self) -> Result<(), VmError> {
        let (tx, rx) = mpsc::channel();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            // SAFETY: on the VM queue.
            let r = unsafe { vm.get().requestStopWithError() }.map_err(|e| ns_error(&e));
            let _ = tx.send(r);
        });
        rx.recv()
            .map_err(|_| VmError::Op("VM queue closed".into()))?
            .map_err(VmError::Op)
    }

    /// Hard stop (pull the plug). Waits up to `timeout`.
    pub fn force_stop(&self, timeout: Duration) -> Result<(), VmError> {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            let vm = vm.get();
            // SAFETY: on the VM queue.
            if !unsafe { vm.canStop() } {
                let _ = tx.send(Ok(()));
                return;
            }
            let block = RcBlock::new(move |err: *mut NSError| {
                // SAFETY: the framework passes null or a valid NSError.
                let _ = tx.send(match unsafe { ns_error_ptr(err) } {
                    None => Ok(()),
                    Some(e) => Err(e),
                });
            });
            // SAFETY: on the VM queue; the framework retains the block.
            unsafe { vm.stopWithCompletionHandler(&block) };
        });
        match rx.recv_timeout(timeout) {
            Ok(r) => r.map_err(VmError::Op),
            Err(_) => Err(VmError::Timeout(timeout)),
        }
    }
}

fn build_config(
    spec: VmSpec,
    console_w: OwnedFd,
) -> Result<Retained<VZVirtualMachineConfiguration>, VmError> {
    // SAFETY: plain object construction and property setters on objects we
    // own exclusively; no VM exists yet, so no queue requirement applies.
    unsafe {
        let boot = VZLinuxBootLoader::initWithKernelURL(
            VZLinuxBootLoader::alloc(),
            &file_url(&spec.kernel),
        );
        boot.setCommandLine(&NSString::from_str(&spec.cmdline));
        boot.setInitialRamdiskURL(Some(&file_url(&spec.initramfs)));

        let config = VZVirtualMachineConfiguration::new();
        config.setBootLoader(Some(&boot));
        config.setPlatform(&VZGenericPlatformConfiguration::new());
        config.setCPUCount(spec.cpus as usize);
        config.setMemorySize(spec.memory_bytes);

        // Disks: vda = read-only root, vdb = data.
        let mut disks: Vec<Retained<VZStorageDeviceConfiguration>> = Vec::new();
        let root = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
            VZDiskImageStorageDeviceAttachment::alloc(),
            &file_url(&spec.root_disk),
            true,
            VZDiskImageCachingMode::Cached,
            VZDiskImageSynchronizationMode::None,
        )
        .map_err(|e| VmError::Config(format!("root disk: {}", ns_error(&e))))?;
        disks.push(
            VZVirtioBlockDeviceConfiguration::initWithAttachment(
                VZVirtioBlockDeviceConfiguration::alloc(),
                &root,
            )
            .into_super(),
        );
        if let Some(data) = &spec.data_disk {
            let att = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &file_url(data),
                false,
                VZDiskImageCachingMode::Automatic,
                VZDiskImageSynchronizationMode::Fsync,
            )
            .map_err(|e| VmError::Config(format!("data disk: {}", ns_error(&e))))?;
            disks.push(
                VZVirtioBlockDeviceConfiguration::initWithAttachment(
                    VZVirtioBlockDeviceConfiguration::alloc(),
                    &att,
                )
                .into_super(),
            );
        }
        config.setStorageDevices(&NSArray::from_retained_slice(&disks));

        // Network: file-handle attachment to gvproxy.
        if let Some(net) = spec.network {
            let fh = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
                NSFileHandle::alloc(),
                net.fd.into_raw_fd(),
                true,
            );
            let att = VZFileHandleNetworkDeviceAttachment::initWithFileHandle(
                VZFileHandleNetworkDeviceAttachment::alloc(),
                &fh,
            );
            att.setMaximumTransmissionUnit(net.mtu as isize);
            let nic = VZVirtioNetworkDeviceConfiguration::new();
            nic.setAttachment(Some(&att));
            let mac =
                VZMACAddress::initWithString(VZMACAddress::alloc(), &NSString::from_str(&net.mac))
                    .ok_or_else(|| VmError::Config(format!("bad MAC address {}", net.mac)))?;
            nic.setMACAddress(&mac);
            config.setNetworkDevices(&NSArray::from_retained_slice(&[nic.into_super()]));
        }

        // Shared folders and Rosetta.
        let mut fs: Vec<Retained<VZDirectorySharingDeviceConfiguration>> = Vec::new();
        if !spec.shares.is_empty() {
            let mut keys = Vec::new();
            let mut dirs = Vec::new();
            for (name, path) in &spec.shares {
                if !path.is_dir() {
                    continue;
                }
                keys.push(NSString::from_str(name));
                dirs.push(VZSharedDirectory::initWithURL_readOnly(
                    VZSharedDirectory::alloc(),
                    &file_url(path),
                    false,
                ));
            }
            let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
            let dir_refs: Vec<&VZSharedDirectory> = dirs.iter().map(|d| &**d).collect();
            let dict: Retained<NSDictionary<NSString, VZSharedDirectory>> =
                NSDictionary::from_slices(&key_refs, &dir_refs);
            let share = VZMultipleDirectoryShare::initWithDirectories(
                VZMultipleDirectoryShare::alloc(),
                &dict,
            );
            let dev = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                VZVirtioFileSystemDeviceConfiguration::alloc(),
                &NSString::from_str(SHARES_TAG),
            );
            dev.setShare(Some(&share));
            fs.push(dev.into_super());
        }
        if spec.rosetta
            && VZLinuxRosettaDirectoryShare::availability() == VZLinuxRosettaAvailability::Installed
        {
            let share =
                VZLinuxRosettaDirectoryShare::initWithError(VZLinuxRosettaDirectoryShare::alloc())
                    .map_err(|e| VmError::Config(format!("rosetta: {}", ns_error(&e))))?;
            let dev = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                VZVirtioFileSystemDeviceConfiguration::alloc(),
                &NSString::from_str(ROSETTA_TAG),
            );
            dev.setShare(Some(&share));
            fs.push(dev.into_super());
        }
        if !fs.is_empty() {
            config.setDirectorySharingDevices(&NSArray::from_retained_slice(&fs));
        }

        config.setSocketDevices(&NSArray::from_retained_slice(&[
            VZVirtioSocketDeviceConfiguration::new().into_super(),
        ]));
        config.setMemoryBalloonDevices(&NSArray::from_retained_slice(&[
            VZVirtioTraditionalMemoryBalloonDeviceConfiguration::new().into_super(),
        ]));
        config.setEntropyDevices(&NSArray::from_retained_slice(&[
            VZVirtioEntropyDeviceConfiguration::new().into_super(),
        ]));

        let w = NSFileHandle::initWithFileDescriptor_closeOnDealloc(
            NSFileHandle::alloc(),
            console_w.into_raw_fd(),
            true,
        );
        let serial =
            VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                VZFileHandleSerialPortAttachment::alloc(),
                None,
                Some(&w),
            );
        let console = VZVirtioConsoleDeviceSerialPortConfiguration::new();
        console.setAttachment(Some(&serial));
        config.setSerialPorts(&NSArray::from_retained_slice(&[console.into_super()]));

        Ok(config)
    }
}
