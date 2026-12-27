use crate::models::Account;
use crate::modules::{db, device, process, version};
use std::collections::HashMap;
use std::fs;
// Command 仅用于 macos/Linux 分支（security / secret-tool / kill），Windows 裁剪不导入以免 unused
#[cfg(not(windows))]
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// System Keychain/Secret-Service passive read cache & denial-suppression coordinator.
///
/// Kept cross-platform so its state-machine and failure-classification logic are unit-tested
/// across Ubuntu/Windows/macOS CI while macOS and Linux use it to serialize credential
/// lookups (`security find-generic-password` / `secret-tool lookup`), avoid concurrent Keychain
/// password dialog storms, and suppress passive re-probes once the user cancels or denies
/// a prompt until an explicit write/switch calls `invalidate()`. Active writes on macOS use
/// native `Security.framework` FFI (`SecItemAdd` with unrestricted `SecAccessRef`) so credentials
/// never appear in process `argv` and aren't limited by `security -i`'s 4KB line buffer.
#[allow(dead_code)]
const KEYCHAIN_PASSIVE_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum KeychainLookupOutcome {
    Found(String),
    NotFound,
    Denied(String),
}

#[allow(dead_code)]
struct KeychainCacheSlot {
    outcome: Option<(KeychainLookupOutcome, Instant)>,
}

#[allow(dead_code)]
type KeychainSlotMap = HashMap<(String, String), Arc<Mutex<KeychainCacheSlot>>>;

#[allow(dead_code)]
pub(crate) struct KeychainReadCoordinator {
    slots: Mutex<KeychainSlotMap>,
    success_ttl: Duration,
    /// `None` suppresses passive retries after `Denied` indefinitely until `invalidate()`.
    denied_cooldown: Option<Duration>,
}

#[allow(dead_code)]
impl KeychainReadCoordinator {
    fn new(success_ttl: Duration, denied_cooldown: Option<Duration>) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            success_ttl,
            denied_cooldown,
        }
    }

    fn slot_for(&self, service: &str, account: &str) -> Arc<Mutex<KeychainCacheSlot>> {
        let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        map.entry((service.to_string(), account.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(KeychainCacheSlot { outcome: None })))
            .clone()
    }

    /// Execute a single-flight Keychain lookup for `(service, account)`.
    /// Concurrent readers for the same item serialize on the per-item mutex; when `bypass_cache`
    /// is false, recent `Found`/`NotFound` results (60s) and `Denied` results (sticky until
    /// `invalidate()`) are served without re-invoking external keychain tools.
    pub(crate) fn read_with<F>(
        &self,
        service: &str,
        account: &str,
        bypass_cache: bool,
        fetch: F,
    ) -> KeychainLookupOutcome
    where
        F: FnOnce() -> KeychainLookupOutcome,
    {
        let slot = self.slot_for(service, account);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

        if !bypass_cache {
            if let Some((ref cached, at)) = guard.outcome {
                let still_valid = match cached {
                    KeychainLookupOutcome::Denied(_) => match self.denied_cooldown {
                        Some(ttl) => at.elapsed() < ttl,
                        None => true,
                    },
                    KeychainLookupOutcome::Found(_) | KeychainLookupOutcome::NotFound => {
                        at.elapsed() < self.success_ttl
                    }
                };
                if still_valid {
                    return cached.clone();
                }
            }
        }

        let outcome = fetch();
        guard.outcome = Some((outcome.clone(), Instant::now()));
        outcome
    }

    pub(crate) fn invalidate(&self, service: &str, account: &str) {
        let slot = self.slot_for(service, account);
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.outcome = None;
    }
}

#[allow(dead_code)]
pub(crate) fn classify_macos_security_failure(
    exit_code: Option<i32>,
    stderr: &str,
) -> KeychainLookupOutcome {
    let trimmed = stderr.trim();
    let lower = trimmed.to_lowercase();

    // errSecItemNotFound (44) means the entry genuinely does not exist (no user prompt shown).
    if exit_code == Some(44) || lower.contains("could not be found") {
        return KeychainLookupOutcome::NotFound;
    }

    // errSecInteractionNotAllowed (36), errSecAuthFailed (51), errSecUserCanceled (128),
    // or explicit macOS Keychain denial/cancellation diagnostics -> back off via cooldown.
    if matches!(exit_code, Some(36 | 51 | 128))
        || lower.contains("user interaction is not allowed")
        || lower.contains("user canceled")
        || lower.contains("user cancelled")
        || lower.contains("canceled")
        || lower.contains("cancelled")
        || lower.contains("denied")
        || lower.contains("authentication failed")
        || lower.contains("authfailed")
        || lower.contains("errsecusercanceled")
        || lower.contains("errsecinteractionnotallowed")
    {
        let reason = if trimmed.is_empty() {
            format!("macOS Keychain access denied (exit {:?})", exit_code)
        } else {
            trimmed.to_string()
        };
        return KeychainLookupOutcome::Denied(reason);
    }

    KeychainLookupOutcome::NotFound
}

#[allow(dead_code)]
pub(crate) fn classify_linux_secret_tool_failure(
    exit_code: Option<i32>,
    stderr: &str,
) -> KeychainLookupOutcome {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return KeychainLookupOutcome::NotFound;
    }

    let lower = trimmed.to_lowercase();
    if lower.contains("not found") || lower.contains("no matching item") {
        return KeychainLookupOutcome::NotFound;
    }

    // Only back off with Denied when secret-tool reports an explicit permission/unlock/prompt
    // rejection or Secret Service / D-Bus failure, not benign GTK/GLib/dbind warnings.
    if lower.contains("denied")
        || lower.contains("locked")
        || lower.contains("unlock")
        || lower.contains("canceled")
        || lower.contains("cancelled")
        || lower.contains("dismissed")
        || lower.contains("authentication failed")
        || lower.contains("permission")
        || lower.contains("unauthorized")
        || lower.contains("not allowed")
        || lower.contains("org.freedesktop.secrets")
        || lower.contains("secret service")
        || lower.contains("d-bus")
        || lower.contains("dbus")
        || lower.contains("cannot autolaunch")
        || lower.contains("daemon")
    {
        return KeychainLookupOutcome::Denied(trimmed.to_string());
    }

    let _ = exit_code;
    KeychainLookupOutcome::NotFound
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn system_keychain_coordinator() -> &'static KeychainReadCoordinator {
    static COORDINATOR: OnceLock<KeychainReadCoordinator> = OnceLock::new();
    COORDINATOR.get_or_init(|| KeychainReadCoordinator::new(KEYCHAIN_PASSIVE_CACHE_TTL, None))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn invalidate_system_keychain_cache(service: &str, account: &str) {
    system_keychain_coordinator().invalidate(service, account);
}

/// macOS Keychain interoperability contract (Issue #4043 / PR #4097 / PR #4111 / PR #4114):
/// 1. `agy` CLI (go-keyring) and Antigravity 2.0+ read/write `gemini:antigravity` via `/usr/bin/security`,
///    which stamps `PartitionID = apple-tool:` and `ChangeACL = []`. Because ad-hoc/non-Apple builds of
///    Antigravity Tools are outside `apple-tool:`, native FFI reads of `apple-tool:` items always fail with
///    `-25293` (`errSecAuthFailed`) and native FFI writes stamp `cdhash:` (breaking `agy` CLI).
/// 2. Therefore sub-3.9KB writes MUST delete any existing item first (`SecItemDelete` / `delete-generic-password`)
///    and add via `/usr/bin/security -i` WITHOUT `-U` (never trigger `SSKey::changeAcl` deadlock on empty ChangeACL).
/// 3. `/usr/bin/security` reads MUST ONLY execute after silent FFI preflight (`ScopedNoKeychainUi`) confirms:
///    default keychain is unlocked, every PartitionID ACL contains `apple-tool:` with no `cdhash:`, and a
///    non-passphrase Decrypt ACL explicitly allows `<ANY>` or `/usr/bin/security`, always bounded by a 5s timeout.
#[cfg(target_os = "macos")]
mod macos_keychain_ffi {
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFBooleanRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type SecAccessRef = *const c_void;
    type SecACLRef = *const c_void;
    type SecTrustedApplicationRef = *const c_void;
    type SecKeychainRef = *const c_void;
    type SecKeychainItemRef = *const c_void;
    type CFIndex = isize;
    type CFStringEncoding = u32;
    type Boolean = u8;
    type OSStatus = i32;
    type SecKeychainStatus = u32;
    type SecKeychainPromptSelector = u16;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_USER_CANCELED: OSStatus = -128;
    const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
    pub(super) const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const K_SEC_UNLOCK_STATE_STATUS: SecKeychainStatus = 1;
    const K_SEC_READ_PERM_STATUS: SecKeychainStatus = 2;
    const K_SEC_WRITE_PERM_STATUS: SecKeychainStatus = 4;
    const K_SEC_KEYCHAIN_PROMPT_REQUIRE_PASSPHRASE: SecKeychainPromptSelector = 1;

    pub(super) struct CfGuard(CFTypeRef);

    impl CfGuard {
        unsafe fn from_create(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self(ptr))
            }
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        static kCFTypeArrayCallBacks: c_void;
        static kCFBooleanTrue: CFBooleanRef;

        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: Boolean,
        ) -> CFStringRef;
        fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFArrayCreate(
            allocator: CFAllocatorRef,
            values: *const *const c_void,
            num_values: CFIndex,
            callbacks: *const c_void,
        ) -> CFArrayRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> CFTypeRef;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut std::os::raw::c_char,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> Boolean;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrLabel: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecAttrAccess: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecReturnRef: CFStringRef;
        static kSecUseAuthenticationUI: CFStringRef;
        static kSecUseAuthenticationUIFail: CFStringRef;

        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        static kSecACLAuthorizationDecrypt: CFStringRef;
        static kSecACLAuthorizationPartitionID: CFStringRef;
        fn SecAccessCreate(
            descriptor: CFStringRef,
            trustedlist: CFArrayRef,
            access_ref: *mut SecAccessRef,
        ) -> OSStatus;
        fn SecAccessCopyMatchingACLList(
            access_ref: SecAccessRef,
            authorization_tag: CFTypeRef,
        ) -> CFArrayRef;
        fn SecACLCopyContents(
            acl: SecACLRef,
            application_list: *mut CFArrayRef,
            description: *mut CFStringRef,
            prompt_selector: *mut SecKeychainPromptSelector,
        ) -> OSStatus;
        fn SecACLSetContents(
            acl: SecACLRef,
            application_list: CFArrayRef,
            description: CFStringRef,
            prompt_selector: SecKeychainPromptSelector,
        ) -> OSStatus;
        fn SecACLCreateWithSimpleContents(
            access: SecAccessRef,
            application_list: CFArrayRef,
            description: CFStringRef,
            prompt_selector: SecKeychainPromptSelector,
            new_acl: *mut SecACLRef,
        ) -> OSStatus;
        fn SecACLUpdateAuthorizations(acl: SecACLRef, authorizations: CFArrayRef) -> OSStatus;
        fn SecKeychainGetUserInteractionAllowed(state: *mut Boolean) -> OSStatus;
        fn SecKeychainSetUserInteractionAllowed(state: Boolean) -> OSStatus;
        fn SecKeychainCopyDefault(keychain: *mut SecKeychainRef) -> OSStatus;
        fn SecKeychainGetStatus(
            keychain: SecKeychainRef,
            keychain_status: *mut SecKeychainStatus,
        ) -> OSStatus;
        fn SecKeychainItemCopyAccess(
            item_ref: SecKeychainItemRef,
            access: *mut SecAccessRef,
        ) -> OSStatus;
        fn SecTrustedApplicationCopyData(
            app_ref: SecTrustedApplicationRef,
            data: *mut CFDataRef,
        ) -> OSStatus;
    }

    fn trusted_app_list_allows_security_cli(app_list: CFArrayRef) -> bool {
        let count = unsafe { CFArrayGetCount(app_list) };
        for idx in 0..count {
            let app_ref = unsafe { CFArrayGetValueAtIndex(app_list, idx) };
            if app_ref.is_null() {
                continue;
            }
            let mut data_raw: CFDataRef = std::ptr::null();
            if unsafe { SecTrustedApplicationCopyData(app_ref, &mut data_raw) } != ERR_SEC_SUCCESS
                || data_raw.is_null()
            {
                continue;
            }
            let Some(data_guard) = (unsafe { CfGuard::from_create(data_raw) }) else {
                continue;
            };
            let len = unsafe { CFDataGetLength(data_guard.as_ptr()) };
            let ptr = unsafe { CFDataGetBytePtr(data_guard.as_ptr()) };
            if len <= 0 || ptr.is_null() {
                continue;
            }
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            let trimmed = bytes
                .split(|&b| b == 0)
                .next()
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or("");
            if trimmed == "/usr/bin/security" {
                return true;
            }
        }
        false
    }

    fn cf_string_to_rust(s: CFStringRef) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let len = unsafe { CFStringGetLength(s) };
        let max_size = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) };
        if max_size < 0 {
            return None;
        }
        let mut buf = vec![0u8; max_size as usize + 1];
        let ok = unsafe {
            CFStringGetCString(
                s,
                buf.as_mut_ptr() as *mut std::os::raw::c_char,
                buf.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        if ok == 0 {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..nul]).to_string())
    }

    fn make_cf_string(s: &str) -> Result<CfGuard, String> {
        let len = CFIndex::try_from(s.len()).map_err(|_| "Keychain string too long".to_string())?;
        let ptr = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                len,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        unsafe { CfGuard::from_create(ptr) }
            .ok_or_else(|| "CFStringCreateWithBytes failed".to_string())
    }

    fn make_cf_data(bytes: &[u8]) -> Result<CfGuard, String> {
        let len =
            CFIndex::try_from(bytes.len()).map_err(|_| "Keychain payload too long".to_string())?;
        let ptr = unsafe { CFDataCreate(std::ptr::null(), bytes.as_ptr(), len) };
        unsafe { CfGuard::from_create(ptr) }.ok_or_else(|| "CFDataCreate failed".to_string())
    }

    fn make_cf_dict(keys: &[CFTypeRef], values: &[CFTypeRef]) -> Result<CfGuard, String> {
        debug_assert_eq!(keys.len(), values.len());
        let dict = unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as CFIndex,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            )
        };
        unsafe { CfGuard::from_create(dict) }.ok_or_else(|| "CFDictionaryCreate failed".to_string())
    }

    /// Build a permissive `SecAccessRef` (equivalent to `security add-generic-password -A`)
    /// so external signed binaries (`agy`, `Antigravity.app`, `agy_acp_server`) can read
    /// the credential without triggering macOS Keychain password prompts.
    fn create_unrestricted_access(
        descriptor: &CfGuard,
        include_partition_acl: bool,
    ) -> Result<CfGuard, String> {
        let mut access_raw: SecAccessRef = std::ptr::null();
        let status =
            unsafe { SecAccessCreate(descriptor.as_ptr(), std::ptr::null(), &mut access_raw) };
        if status != ERR_SEC_SUCCESS || access_raw.is_null() {
            return Err(format!("SecAccessCreate failed (OSStatus {})", status));
        }
        let access = unsafe { CfGuard::from_create(access_raw) }
            .ok_or_else(|| "SecAccessCreate returned null".to_string())?;

        // Target only the decrypt ACL so the written Keychain item requires no
        // per-app ACL prompt when Antigravity IDE or helper tools read it later.
        let acl_list_raw: CFArrayRef = unsafe {
            SecAccessCopyMatchingACLList(access.as_ptr(), kSecACLAuthorizationDecrypt as CFTypeRef)
        };
        let acl_list = unsafe { CfGuard::from_create(acl_list_raw) }
            .ok_or_else(|| "SecAccessCopyMatchingACLList returned null".to_string())?;

        let count = unsafe { CFArrayGetCount(acl_list.as_ptr()) };
        let mut updated_count = 0isize;
        for idx in 0..count {
            let acl = unsafe { CFArrayGetValueAtIndex(acl_list.as_ptr(), idx) };
            if acl.is_null() {
                continue;
            }
            let mut app_list_raw: CFArrayRef = std::ptr::null();
            let mut desc_raw: CFStringRef = std::ptr::null();
            let mut prompt_selector: SecKeychainPromptSelector = 0;
            let acl_status = unsafe {
                SecACLCopyContents(acl, &mut app_list_raw, &mut desc_raw, &mut prompt_selector)
            };
            if acl_status != ERR_SEC_SUCCESS {
                return Err(format!(
                    "SecACLCopyContents failed (OSStatus {})",
                    acl_status
                ));
            }
            let _app_list_guard = unsafe { CfGuard::from_create(app_list_raw) };
            let desc_guard = unsafe { CfGuard::from_create(desc_raw) };
            let set_status = unsafe {
                SecACLSetContents(
                    acl,
                    std::ptr::null(),
                    desc_guard
                        .as_ref()
                        .map(|d| d.as_ptr())
                        .unwrap_or(descriptor.as_ptr()),
                    0,
                )
            };
            if set_status != ERR_SEC_SUCCESS {
                return Err(format!(
                    "SecACLSetContents failed (OSStatus {})",
                    set_status
                ));
            }
            updated_count += 1;
        }

        if updated_count == 0 {
            return Err(
                "SecAccessCopyMatchingACLList returned no decrypt ACLs to relax".to_string(),
            );
        }

        if include_partition_acl {
            const PARTITION_PLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Partitions</key>\n\t<array>\n\t\t<string>apple-tool:</string>\n\t\t<string>apple:</string>\n\t\t<string>unsigned:</string>\n\t\t<string>teamid:EQHXZ8M8AV</string>\n\t</array>\n</dict>\n</plist>\n";
            let mut hex_plist = String::with_capacity(PARTITION_PLIST.len() * 2);
            for b in PARTITION_PLIST.as_bytes() {
                use std::fmt::Write as _;
                let _ = write!(&mut hex_plist, "{:02x}", b);
            }
            let partition_desc = make_cf_string(&hex_plist)?;
            let mut partition_acl_raw: SecACLRef = std::ptr::null();
            let create_acl_status = unsafe {
                SecACLCreateWithSimpleContents(
                    access.as_ptr(),
                    std::ptr::null(),
                    partition_desc.as_ptr(),
                    0,
                    &mut partition_acl_raw,
                )
            };
            if create_acl_status != ERR_SEC_SUCCESS || partition_acl_raw.is_null() {
                return Err(format!(
                    "SecACLCreateWithSimpleContents failed (OSStatus {})",
                    create_acl_status
                ));
            }
            let partition_acl = unsafe { CfGuard::from_create(partition_acl_raw) }
                .ok_or_else(|| "SecACLCreateWithSimpleContents returned null".to_string())?;
            let tag = unsafe { kSecACLAuthorizationPartitionID };
            let auth_tags_raw = unsafe {
                CFArrayCreate(
                    std::ptr::null(),
                    &tag as *const CFStringRef,
                    1,
                    &kCFTypeArrayCallBacks as *const c_void,
                )
            };
            let auth_tags = unsafe { CfGuard::from_create(auth_tags_raw) }
                .ok_or_else(|| "CFArrayCreate returned null".to_string())?;
            let update_status =
                unsafe { SecACLUpdateAuthorizations(partition_acl.as_ptr(), auth_tags.as_ptr()) };
            if update_status != ERR_SEC_SUCCESS {
                return Err(format!(
                    "SecACLUpdateAuthorizations failed (OSStatus {})",
                    update_status
                ));
            }
        }

        Ok(access)
    }

    static USER_INTERACTION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ScopedNoKeychainUi {
        prev_allowed: Boolean,
    }

    impl ScopedNoKeychainUi {
        fn enter() -> Self {
            let mut prev: Boolean = 1;
            unsafe {
                let _ = SecKeychainGetUserInteractionAllowed(&mut prev);
                let _ = SecKeychainSetUserInteractionAllowed(0);
            }
            Self { prev_allowed: prev }
        }
    }

    impl Drop for ScopedNoKeychainUi {
        fn drop(&mut self) {
            unsafe {
                let _ = SecKeychainSetUserInteractionAllowed(self.prev_allowed);
            }
        }
    }

    fn try_add_generic_password(
        service_cf: &CfGuard,
        account_cf: &CfGuard,
        secret_cf: &CfGuard,
        access_cf: Option<&CfGuard>,
    ) -> Result<(), (OSStatus, String)> {
        let (keys, values): (Vec<CFTypeRef>, Vec<CFTypeRef>) = if let Some(access) = access_cf {
            (
                vec![
                    unsafe { kSecClass },
                    unsafe { kSecAttrService },
                    unsafe { kSecAttrAccount },
                    unsafe { kSecAttrLabel },
                    unsafe { kSecValueData },
                    unsafe { kSecAttrAccess },
                ],
                vec![
                    unsafe { kSecClassGenericPassword },
                    service_cf.as_ptr(),
                    account_cf.as_ptr(),
                    service_cf.as_ptr(),
                    secret_cf.as_ptr(),
                    access.as_ptr(),
                ],
            )
        } else {
            (
                vec![
                    unsafe { kSecClass },
                    unsafe { kSecAttrService },
                    unsafe { kSecAttrAccount },
                    unsafe { kSecAttrLabel },
                    unsafe { kSecValueData },
                ],
                vec![
                    unsafe { kSecClassGenericPassword },
                    service_cf.as_ptr(),
                    account_cf.as_ptr(),
                    service_cf.as_ptr(),
                    secret_cf.as_ptr(),
                ],
            )
        };

        let attrs = make_cf_dict(&keys, &values).map_err(|e| (0, e))?;

        let mut status = unsafe { SecItemAdd(attrs.as_ptr(), std::ptr::null_mut()) };
        if status == ERR_SEC_DUPLICATE_ITEM {
            let delete_query = unsafe {
                make_cf_dict(
                    &[kSecClass, kSecAttrService, kSecAttrAccount],
                    &[
                        kSecClassGenericPassword,
                        service_cf.as_ptr(),
                        account_cf.as_ptr(),
                    ],
                )
            };
            if let Ok(dq) = delete_query {
                let _ = unsafe { SecItemDelete(dq.as_ptr()) };
            }
            status = unsafe { SecItemAdd(attrs.as_ptr(), std::ptr::null_mut()) };
        }

        if status != ERR_SEC_SUCCESS {
            return Err((
                status,
                format!("macOS Keychain SecItemAdd failed (OSStatus {})", status),
            ));
        }
        Ok(())
    }

    pub(super) fn write_generic_password(
        service: &str,
        account: &str,
        secret: &str,
    ) -> Result<(), String> {
        let _lock = USER_INTERACTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _no_ui = ScopedNoKeychainUi::enter();

        let service_cf = make_cf_string(service)?;
        let account_cf = make_cf_string(account)?;
        let secret_cf = make_cf_data(secret.as_bytes())?;

        let delete_query = unsafe {
            make_cf_dict(
                &[kSecClass, kSecAttrService, kSecAttrAccount],
                &[
                    kSecClassGenericPassword,
                    service_cf.as_ptr(),
                    account_cf.as_ptr(),
                ],
            )?
        };
        let del_status = unsafe { SecItemDelete(delete_query.as_ptr()) };
        if del_status != ERR_SEC_SUCCESS && del_status != ERR_SEC_ITEM_NOT_FOUND {
            tracing::debug!(
                "SecItemDelete returned OSStatus {} for {}:{}",
                del_status,
                service,
                account
            );
        }

        // 1. Prefer explicit PartitionID ACL for cross-app interop without prompts
        if let Ok(access_cf) = create_unrestricted_access(&service_cf, true) {
            if try_add_generic_password(&service_cf, &account_cf, &secret_cf, Some(&access_cf))
                .is_ok()
            {
                return Ok(());
            }
        }

        // 2. Fall back to unrestricted decrypt ACL without partition
        if let Ok(fallback_access) = create_unrestricted_access(&service_cf, false) {
            if try_add_generic_password(
                &service_cf,
                &account_cf,
                &secret_cf,
                Some(&fallback_access),
            )
            .is_ok()
            {
                return Ok(());
            }
        }

        // 3. Fall back to standard item without custom SecAccessRef (default ACL, completely non-prompting)
        try_add_generic_password(&service_cf, &account_cf, &secret_cf, None).map_err(|(_, msg)| msg)
    }

    pub(super) enum SilentKeychainRead {
        Found(String),
        NotFound,
        InteractionRequired(OSStatus),
        NeedsSubprocessFallback,
        Denied(OSStatus),
    }

    pub(super) fn read_generic_password_silent(service: &str, account: &str) -> SilentKeychainRead {
        let Ok(service_cf) = make_cf_string(service) else {
            return SilentKeychainRead::NeedsSubprocessFallback;
        };
        let Ok(account_cf) = make_cf_string(account) else {
            return SilentKeychainRead::NeedsSubprocessFallback;
        };
        let Ok(query) = (unsafe {
            make_cf_dict(
                &[
                    kSecClass,
                    kSecAttrService,
                    kSecAttrAccount,
                    kSecReturnData,
                    kSecUseAuthenticationUI,
                ],
                &[
                    kSecClassGenericPassword,
                    service_cf.as_ptr(),
                    account_cf.as_ptr(),
                    kCFBooleanTrue,
                    kSecUseAuthenticationUIFail,
                ],
            )
        }) else {
            return SilentKeychainRead::NeedsSubprocessFallback;
        };

        // `kSecUseAuthenticationUIFail` only applies to Data Protection keychains on macOS;
        // legacy file-based keychains ignore it and still pop up modal dialogs on partition
        // mismatch. Disable user interaction around `SecItemCopyMatching` so passive reads
        // never prompt and authoritative reads can fall back to `/usr/bin/security`.
        let mut result_raw: CFTypeRef = std::ptr::null();
        let status = {
            let _lock = USER_INTERACTION_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _no_ui = ScopedNoKeychainUi::enter();
            unsafe { SecItemCopyMatching(query.as_ptr(), &mut result_raw) }
        };
        match status {
            ERR_SEC_SUCCESS => {
                let Some(data_guard) = (unsafe { CfGuard::from_create(result_raw) }) else {
                    return SilentKeychainRead::NotFound;
                };
                let len = unsafe { CFDataGetLength(data_guard.as_ptr()) };
                if len <= 0 {
                    return SilentKeychainRead::Found(String::new());
                }
                let ptr = unsafe { CFDataGetBytePtr(data_guard.as_ptr()) };
                if ptr.is_null() {
                    return SilentKeychainRead::Denied(status);
                }
                let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
                SilentKeychainRead::Found(String::from_utf8_lossy(bytes).trim().to_string())
            }
            ERR_SEC_ITEM_NOT_FOUND => SilentKeychainRead::NotFound,
            ERR_SEC_INTERACTION_NOT_ALLOWED | ERR_SEC_AUTH_FAILED => {
                SilentKeychainRead::InteractionRequired(status)
            }
            ERR_SEC_USER_CANCELED => SilentKeychainRead::Denied(status),
            _ => SilentKeychainRead::Denied(status),
        }
    }

    fn is_default_keychain_unlocked_locked(require_write: bool) -> bool {
        let mut kc_raw: SecKeychainRef = std::ptr::null();
        if unsafe { SecKeychainCopyDefault(&mut kc_raw) } != ERR_SEC_SUCCESS || kc_raw.is_null() {
            return false;
        }
        let Some(kc) = (unsafe { CfGuard::from_create(kc_raw) }) else {
            return false;
        };
        let mut kc_status: SecKeychainStatus = 0;
        if unsafe { SecKeychainGetStatus(kc.as_ptr(), &mut kc_status) } != ERR_SEC_SUCCESS {
            return false;
        }
        let required = K_SEC_UNLOCK_STATE_STATUS
            | if require_write {
                K_SEC_WRITE_PERM_STATUS
            } else {
                K_SEC_READ_PERM_STATUS
            };
        (kc_status & required) == required
    }

    pub(super) fn is_default_keychain_unlocked(require_write: bool) -> bool {
        let _lock = USER_INTERACTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _no_ui = ScopedNoKeychainUi::enter();
        is_default_keychain_unlocked_locked(require_write)
    }

    pub(super) fn can_read_via_security_cli_without_prompt(service: &str, account: &str) -> bool {
        let _lock = USER_INTERACTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _no_ui = ScopedNoKeychainUi::enter();

        if !is_default_keychain_unlocked_locked(false) {
            return false;
        }

        let (Ok(service_cf), Ok(account_cf)) = (make_cf_string(service), make_cf_string(account))
        else {
            return false;
        };
        let Ok(query) = (unsafe {
            make_cf_dict(
                &[
                    kSecClass,
                    kSecAttrService,
                    kSecAttrAccount,
                    kSecReturnRef,
                    kSecUseAuthenticationUI,
                ],
                &[
                    kSecClassGenericPassword,
                    service_cf.as_ptr(),
                    account_cf.as_ptr(),
                    kCFBooleanTrue,
                    kSecUseAuthenticationUIFail,
                ],
            )
        }) else {
            return false;
        };

        let mut item_raw: CFTypeRef = std::ptr::null();
        if unsafe { SecItemCopyMatching(query.as_ptr(), &mut item_raw) } != ERR_SEC_SUCCESS
            || item_raw.is_null()
        {
            return false;
        }
        let Some(item) = (unsafe { CfGuard::from_create(item_raw) }) else {
            return false;
        };

        let mut access_raw: SecAccessRef = std::ptr::null();
        if unsafe { SecKeychainItemCopyAccess(item.as_ptr(), &mut access_raw) } != ERR_SEC_SUCCESS
            || access_raw.is_null()
        {
            return false;
        }
        let Some(access) = (unsafe { CfGuard::from_create(access_raw) }) else {
            return false;
        };

        let mut has_partition_acl = false;
        let part_acls_raw = unsafe {
            SecAccessCopyMatchingACLList(
                access.as_ptr(),
                kSecACLAuthorizationPartitionID as CFTypeRef,
            )
        };
        if let Some(part_acls) = unsafe { CfGuard::from_create(part_acls_raw) } {
            let count = unsafe { CFArrayGetCount(part_acls.as_ptr()) };
            if count > 0 {
                // `SecItemAdd` from non-Apple callers leaves a `cdhash:` partition ACL appended
                // by `securityd` even when `SecACLCreateWithSimpleContents` supplies `apple-tool:`.
                // Every partition ACL must include `apple-tool:` without `cdhash:` for `/usr/bin/security`
                // to read without a XARA modal prompt.
                let mut all_apple_tool = true;
                for idx in 0..count {
                    let acl = unsafe { CFArrayGetValueAtIndex(part_acls.as_ptr(), idx) };
                    if acl.is_null() {
                        all_apple_tool = false;
                        break;
                    }
                    let mut app_list_raw: CFArrayRef = std::ptr::null();
                    let mut desc_raw: CFStringRef = std::ptr::null();
                    let mut prompt_selector: SecKeychainPromptSelector = 0;
                    if unsafe {
                        SecACLCopyContents(
                            acl,
                            &mut app_list_raw,
                            &mut desc_raw,
                            &mut prompt_selector,
                        )
                    } != ERR_SEC_SUCCESS
                    {
                        all_apple_tool = false;
                        break;
                    }
                    let _app_list = unsafe { CfGuard::from_create(app_list_raw) };
                    let desc_guard = unsafe { CfGuard::from_create(desc_raw) };
                    let Some(desc) = desc_guard.and_then(|d| cf_string_to_rust(d.as_ptr())) else {
                        all_apple_tool = false;
                        break;
                    };
                    let lower = desc.to_ascii_lowercase();
                    let matches_apple_tool =
                        lower.contains("6170706c652d746f6f6c3a") || lower.contains("apple-tool:");
                    let has_cdhash = lower.contains("6364686173683a") || lower.contains("cdhash:");
                    if !matches_apple_tool || has_cdhash {
                        all_apple_tool = false;
                        break;
                    }
                }
                if !all_apple_tool {
                    return false;
                }
                has_partition_acl = true;
            }
        }

        let decrypt_acls_raw = unsafe {
            SecAccessCopyMatchingACLList(access.as_ptr(), kSecACLAuthorizationDecrypt as CFTypeRef)
        };
        let Some(decrypt_acls) = (unsafe { CfGuard::from_create(decrypt_acls_raw) }) else {
            return false;
        };
        let decrypt_count = unsafe { CFArrayGetCount(decrypt_acls.as_ptr()) };
        for idx in 0..decrypt_count {
            let acl = unsafe { CFArrayGetValueAtIndex(decrypt_acls.as_ptr(), idx) };
            if acl.is_null() {
                continue;
            }
            let mut app_list_raw: CFArrayRef = std::ptr::null();
            let mut desc_raw: CFStringRef = std::ptr::null();
            let mut prompt_selector: SecKeychainPromptSelector = 0;
            if unsafe {
                SecACLCopyContents(acl, &mut app_list_raw, &mut desc_raw, &mut prompt_selector)
            } != ERR_SEC_SUCCESS
            {
                continue;
            }
            let app_list_guard = unsafe { CfGuard::from_create(app_list_raw) };
            let _desc_guard = unsafe { CfGuard::from_create(desc_raw) };
            if (prompt_selector & K_SEC_KEYCHAIN_PROMPT_REQUIRE_PASSPHRASE) != 0 {
                continue;
            }
            match app_list_guard {
                None => return true,
                Some(app_list) => {
                    if has_partition_acl && trusted_app_list_allows_security_cli(app_list.as_ptr())
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn delete_generic_password_silent(service: &str, account: &str) -> bool {
        let _lock = USER_INTERACTION_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _no_ui = ScopedNoKeychainUi::enter();
        let (Ok(service_cf), Ok(account_cf)) = (make_cf_string(service), make_cf_string(account))
        else {
            return false;
        };
        let Ok(query) = (unsafe {
            make_cf_dict(
                &[kSecClass, kSecAttrService, kSecAttrAccount],
                &[
                    kSecClassGenericPassword,
                    service_cf.as_ptr(),
                    account_cf.as_ptr(),
                ],
            )
        }) else {
            return false;
        };
        let status = unsafe { SecItemDelete(query.as_ptr()) };
        status == ERR_SEC_SUCCESS || status == ERR_SEC_ITEM_NOT_FOUND
    }

    #[cfg(test)]
    pub(super) fn delete_generic_password(service: &str, account: &str) {
        let _ = delete_generic_password_silent(service, account);
    }
}

#[cfg(target_os = "macos")]
const MACOS_SECURITY_CMD_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_os = "macos")]
fn wait_child_with_timeout(
    child: std::process::Child,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let child_pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel::<Result<std::process::Output, std::io::Error>>();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });

    match rx.recv_timeout(timeout) {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(e)) => Err(format!("Failed to wait for macOS security command: {}", e)),
        Err(_) => {
            let _ = Command::new("/bin/kill")
                .args(["-9", &child_pid.to_string()])
                .output();
            let _ = handle.join();
            Err("macOS security command timed out (possible ACL prompt)".to_string())
        }
    }
}

#[cfg(target_os = "macos")]
fn is_safe_security_arg(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\'' | b'\\'))
}

#[cfg(target_os = "macos")]
fn try_write_macos_keychain_via_security_stdin(service: &str, account: &str, secret: &str) -> bool {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::process::Stdio;

    const MAX_SECURITY_STDIN_LINE: usize = 3900;

    if !macos_keychain_ffi::is_default_keychain_unlocked(true) {
        return false;
    }

    if !is_safe_security_arg(service) || !is_safe_security_arg(account) {
        return false;
    }

    let cmd_line = if is_safe_security_arg(secret) {
        format!(
            "add-generic-password -s {} -a {} -w {} -A\n",
            service, account, secret
        )
    } else if secret.len() <= 1900 {
        let mut hex_secret = String::with_capacity(secret.len() * 2);
        for b in secret.as_bytes() {
            let _ = write!(&mut hex_secret, "{:02x}", b);
        }
        format!(
            "add-generic-password -s {} -a {} -X {} -A\n",
            service, account, hex_secret
        )
    } else {
        return false;
    };

    if cmd_line.len() > MAX_SECURITY_STDIN_LINE {
        return false;
    }

    // Delete any pre-existing item from either partition (`cdhash:` or `apple-tool:`)
    // before adding without `-U`, avoiding `SSKey::changeAcl` deadlocks.
    let deleted_or_absent = macos_keychain_ffi::delete_generic_password_silent(service, account);
    if !deleted_or_absent
        && macos_keychain_ffi::can_read_via_security_cli_without_prompt(service, account)
    {
        if let Ok(del_child) = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", service, "-a", account])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            let _ = wait_child_with_timeout(del_child, MACOS_SECURITY_CMD_TIMEOUT);
        }
    }

    let Ok(mut child) = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return false;
    };

    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(cmd_line.as_bytes()).is_err() {
            let _ = wait_child_with_timeout(child, MACOS_SECURITY_CMD_TIMEOUT);
            return false;
        }
    } else {
        let _ = wait_child_with_timeout(child, MACOS_SECURITY_CMD_TIMEOUT);
        return false;
    }

    match wait_child_with_timeout(child, MACOS_SECURITY_CMD_TIMEOUT) {
        Ok(output) => {
            output.status.success() && String::from_utf8_lossy(&output.stderr).trim().is_empty()
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn write_macos_keychain_generic_password(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    let res = if try_write_macos_keychain_via_security_stdin(service, account, secret) {
        Ok(())
    } else {
        macos_keychain_ffi::write_generic_password(service, account, secret)
    };
    // Invalidate even if writing fails (e.g. after SecItemDelete) so the coordinator does
    // not serve a stale cached credential.
    invalidate_system_keychain_cache(service, account);
    res
}

#[cfg(target_os = "macos")]
fn read_macos_keychain_generic_password(
    service: &str,
    account: &str,
    bypass_cache: bool,
) -> KeychainLookupOutcome {
    system_keychain_coordinator().read_with(service, account, bypass_cache, || {
        let ffi_status = match macos_keychain_ffi::read_generic_password_silent(service, account) {
            macos_keychain_ffi::SilentKeychainRead::Found(secret) => {
                return KeychainLookupOutcome::Found(secret);
            }
            macos_keychain_ffi::SilentKeychainRead::NotFound => {
                return KeychainLookupOutcome::NotFound;
            }
            macos_keychain_ffi::SilentKeychainRead::Denied(status) => {
                let reason = format!(
                    "macOS Keychain SecItemCopyMatching denied (OSStatus {})",
                    status
                );
                crate::modules::logger::log_warn(&format!(
                    "[Keychain] macOS Keychain read denied/canceled for {}:{}; suppressing passive probes until explicit switch/write ({})",
                    service,
                    account,
                    reason
                ));
                return KeychainLookupOutcome::Denied(reason);
            }
            macos_keychain_ffi::SilentKeychainRead::InteractionRequired(status) => {
                // Fall through to silent FFI ACL/partition preflight below.
                // Foreign `cdhash:`/`teamid:` items and locked keychains are rejected before
                // spawning `/usr/bin/security` (zero modal prompts, sticky denial in coordinator);
                // verified unlocked `apple-tool:` items safely read via `/usr/bin/security`
                // with 5s timeout and 60s TTL cache so Dashboard stays in sync with `agy` CLI.
                Some(status)
            }
            macos_keychain_ffi::SilentKeychainRead::NeedsSubprocessFallback => None,
        };

        if !macos_keychain_ffi::can_read_via_security_cli_without_prompt(service, account) {
            let reason = match ffi_status {
                Some(status) => format!(
                    "macOS Keychain item is locked or lacks apple-tool partition ACL (FFI OSStatus {}); skipping /usr/bin/security to prevent modal prompt",
                    status
                ),
                None => "macOS Keychain item is locked or lacks apple-tool partition ACL; skipping /usr/bin/security to prevent modal prompt".to_string(),
            };
            crate::modules::logger::log_warn(&format!(
                "[Keychain] {} for {}:{}",
                reason, service, account
            ));
            return KeychainLookupOutcome::Denied(reason);
        }

        use std::process::Stdio;
        let child = match Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", service, "-a", account, "-w"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                crate::modules::logger::log_warn(&format!(
                    "[Keychain] Failed to invoke /usr/bin/security for {}:{}: {}",
                    service, account, e
                ));
                return KeychainLookupOutcome::NotFound;
            }
        };

        match wait_child_with_timeout(child, MACOS_SECURITY_CMD_TIMEOUT) {
            Ok(output) if output.status.success() => KeychainLookupOutcome::Found(
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            ),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let outcome = classify_macos_security_failure(output.status.code(), &stderr);
                if let KeychainLookupOutcome::Denied(ref reason) = outcome {
                    crate::modules::logger::log_warn(&format!(
                        "[Keychain] macOS Keychain read denied/canceled for {}:{}; suppressing passive probes until explicit switch/write ({})",
                        service,
                        account,
                        reason
                    ));
                }
                outcome
            }
            Err(err) => {
                crate::modules::logger::log_warn(&format!(
                    "[Keychain] /usr/bin/security read aborted for {}:{}: {}",
                    service, account, err
                ));
                KeychainLookupOutcome::Denied(err)
            }
        }
    })
}

#[allow(async_fn_in_trait)]
pub trait SystemIntegration: Send + Sync {
    /// 当切换账号时执行的系统层操作（如杀进程、写入文件、注入数据库）
    async fn on_account_switch(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
    ) -> Result<(), String>;

    /// 带显式已核准 WSL 同步作用域的系统层切换（默认透传给 `on_account_switch`）
    async fn on_account_switch_with_wsl_scope(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
        _verified_wsl_scope: Option<crate::modules::wsl_sync::VerifiedWslSyncScope>,
    ) -> Result<(), String> {
        self.on_account_switch(account, target_ide).await
    }

    /// 更新系统托盘（如果适用）
    fn update_tray(&self);

    /// 发送系统通知
    fn show_notification(&self, title: &str, body: &str);

    /// Whether `on_account_switch` already handled WSL credential sync for `target_ide`.
    fn handles_wsl_sync(&self, _target_ide: Option<&str>) -> bool {
        false
    }
}

/// Check if `target_ide` refers to the Antigravity ACP IDE Plugin (`antigravity-acp`).
pub fn is_acp_target(target_ide: Option<&str>) -> bool {
    matches!(target_ide, Some("acp" | "plugin" | "ide-plugin"))
}

fn desktop_handles_wsl_sync(target_ide: Option<&str>) -> bool {
    target_ide != Some("agy") && !is_acp_target(target_ide)
}

/// 根据目标参数、进程运行态及可执行文件存在性决策最终切换环境
pub fn resolve_effective_target(
    target_ide: Option<&str>,
    classic_running: bool,
    ide_running: bool,
    has_classic_exe: bool,
    ide_exe_path: Option<&str>,
) -> (bool, Option<&'static str>) {
    let is_explicit_ide = target_ide == Some("ide");
    let is_explicit_classic = target_ide == Some("classic");

    if is_explicit_ide {
        return (true, Some("ide"));
    }
    if is_explicit_classic {
        return (false, Some("classic"));
    }

    // target_ide 为 None 或未指定时进行智能环境探查（经典版桌面端优先，严禁仅凭静态 IDE 数据库文件劫持经典版目标）
    let mut is_ide = false;
    if classic_running {
        // 原生经典版正在运行，确定目标为经典版
        is_ide = false;
    } else if ide_running {
        // 经典版未运行，但 IDE 正在运行，推导为 IDE
        is_ide = true;
    } else if has_classic_exe {
        // 原生经典版可执行文件存在，优先保持经典版
        is_ide = false;
    } else if let Some(exe_str) = ide_exe_path {
        // 原生经典版不存在，检查是否存在 IDE 可执行文件
        if process::is_antigravity_ide_str(exe_str) {
            is_ide = true;
        }
    }

    let effective = if is_ide {
        Some("ide")
    } else if is_explicit_classic {
        Some("classic")
    } else {
        None
    };

    (is_ide, effective)
}

/// 桌面版实现：包含完整的进程控制 and UI 同步
pub struct DesktopIntegration {
    pub app_handle: tauri::AppHandle,
}

/// 写入账号凭据：>= 2.0.0 的原生应用走系统 Keyring，旧架构与定制 IDE 走 SQLite 注入。
///
/// 抽成独立函数是为了让「热切号」能在终止 language_server 子进程**之前**完成凭据写入
/// （见 `on_account_switch` 的顺序说明），同时让完整重启路径保持原有的「先杀后写」顺序。
fn apply_account_credentials(
    account: &Account,
    effective_target: Option<&str>,
    is_ide: bool,
    active_exe_path: Option<&std::path::Path>,
) -> Result<(), String> {
    process::ensure_antigravity_log_directories();
    let mut use_keyring = false;

    // 硬防护（issue #3762、issue #3770、issue #3778）：
    // 目标一旦确认为 IDE，执行全链路双写与权威对齐：
    // 1. 注入 SQLite state.vscdb（供 VS Code 界面及扩展前端快速恢复会话与显示）
    // 2. 写入系统 Keyring（服务 gemini:antigravity，供 IDE 2.6.0+ 后台核心 agy 语言服务作为首要真理源读取）
    // 3. 同步写入文件级凭据回退 (~/.gemini/jetski-standalone-oauth-token 与 oauth_creds.json)
    let is_target_ide = is_ide
        || effective_target == Some("ide")
        || (effective_target != Some("classic")
            && active_exe_path
                .map(process::is_antigravity_ide_path)
                .unwrap_or(false));

    if is_target_ide {
        crate::modules::logger::log_info(
            "[Desktop] Target is Antigravity IDE (VS Code architecture); performing dual write (SQLite state.vscdb + system Keyring + file fallback).",
        );

        // 1.1 获取存储路径并写入设备 Profile
        if let Ok(storage_path) = device::get_storage_path(effective_target) {
            if let Some(ref profile) = account.device_profile {
                let _ = device::write_profile(&storage_path, profile);
            }
        }

        // 1.2 注入 SQLite 数据库 (state.vscdb)
        let db_path = db::get_db_path(effective_target)?;
        if db_path.exists() {
            let backup_path = db_path.with_extension("vscdb.backup");
            let _ = fs::copy(&db_path, &backup_path);
        }

        db::inject_token(
            &db_path,
            &account.token.access_token,
            &account.token.refresh_token,
            account.token.expiry_timestamp,
            &account.email,
            account.token.is_gcp_tos,
            account.token.project_id.as_deref(),
            account.token.id_token.as_deref(),
            account.token.oauth_client_key.as_deref(),
            effective_target,
        )?;

        if let Some(ref profile) = account.device_profile {
            let _ = db::write_service_machine_id(&db_path, &profile.dev_device_id);
        }

        // 1.2.1 同步 Electron 经典版/IDE 全局持久化配置 (app_storage.json) 中的条款与协议状态，
        // 彻底消除切号后弹出“One last thing before getting started... / Terms of Service”二次确认卡片 (Fixes #4026)
        device::sync_classic_app_storage_onboarding(
            effective_target,
            &account.email,
            account.token.is_gcp_tos,
        );

        // 1.2.2 同步双槽位凭据（Slot 0 = 107，Slot 1 = 884）：
        // Antigravity IDE 2.10+ 通过 ~/.gemini/bin/agy --hub --app_data_dir=antigravity
        // 与 Classic Antigravity 2.40+ 共享同一套 slottedTokenStorage（Ref #4431）。
        // - 持有 884 凭据时先写 Slot 1（失败则提前返回，不破坏运行中客户端），再写 Slot 0 兼容槽位；
        // - 仅持有 107 凭据时先写 Slot 0，确认就绪后再执行 removeUnified 清理 Slot 1。
        let unified_action =
            resolve_unified_slot_action_for_host(account, active_exe_path, true, false);
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if unified_action == UnifiedSlotAction::SaveUnified {
            sync_unified_app_keyring(account, active_exe_path, true, false)?;
        }

        // 1.3 同步写入系统 Keyring (针对 IDE 2.6.0+ agy 后台语言服务鉴权真理源，Slot 0)
        if let Err(keyring_err) = write_to_system_keyring(account) {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Warning: Failed to write system Keyring for IDE: {}",
                keyring_err
            ));
        }

        // 1.4 同步写入本地文件凭据回退 (~/.gemini/jetski-standalone-oauth-token[-unified] 与 oauth_creds.json)
        if let Err(file_err) = write_to_file_credentials(account, FileCredentialTarget::Shared) {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Warning: Failed to write file credentials for IDE: {}",
                file_err
            ));
        }

        if unified_action == UnifiedSlotAction::RemoveUnified {
            remove_unified_session();
        }
        clear_credential_user_scope();

        return Ok(());
    }

    if !is_target_ide {
        // 经典原生版：自动探测版本号（优先使用预快照路径）
        match version::get_antigravity_version_with_path(
            effective_target,
            active_exe_path.as_deref(),
        ) {
            Ok(ver) => {
                // 如果版本号 >= 2.0.0
                if version::compare_version(&ver.short_version, "2.0.0") != std::cmp::Ordering::Less
                {
                    use_keyring = true;
                    crate::modules::logger::log_info(&format!(
                        "[Desktop] Detected Antigravity version {} >= 2.0.0, using system Keyring.",
                        ver.short_version
                    ));
                } else {
                    crate::modules::logger::log_info(&format!(
                        "[Desktop] Detected Antigravity version {} < 2.0.0, falling back to legacy SQLite injection.",
                        ver.short_version
                    ));
                }
            }
            Err(e) => {
                // 如果探测失败，优先检查本地是否存在可用的 SQLite 数据库 (state.vscdb)
                // 若存在数据库，说明是经典的 VS Code/IDE 架构，优先使用 SQLite 注入，防止无 secret-tool 时报错
                let has_sqlite_db = db::get_db_path(effective_target)
                    .map(|p| p.exists())
                    .unwrap_or(false);

                if has_sqlite_db {
                    use_keyring = false;
                    crate::modules::logger::log_info(&format!(
                        "[Desktop] Failed to detect Antigravity version ({}), but detected existing SQLite database. Falling back to SQLite injection.",
                        e
                    ));
                } else {
                    use_keyring = true;
                    crate::modules::logger::log_warn(&format!(
                        "[Desktop] Failed to detect Antigravity version ({}) and no SQLite database found, defaulting to system Keyring.",
                        e
                    ));
                }
            }
        }
    }

    // ================== Antigravity 经典版/原生应用逻辑 ==================
    // 2.1 写入设备 Profile (若 storage_path 可解析)
    if let Ok(storage_path) = device::get_storage_path(effective_target) {
        if let Some(ref profile) = account.device_profile {
            let _ = device::write_profile(&storage_path, profile);
        }
    }

    // 2.1.1 同步 Electron 经典版专属全局持久化配置 (app_storage.json) 中的条款与协议状态，
    // 彻底消除切号后弹出“One last thing before getting started... / Terms of Service”二次确认卡片 (Fixes #4026)
    device::sync_classic_app_storage_onboarding(
        effective_target,
        &account.email,
        account.token.is_gcp_tos,
    );

    // 2.1.2 同步双槽位凭据（Ref #4269, #4283, #4312, #4431）：
    // 仅在目标账号真正持有 884 凭据时才写 Slot 1（saveUnified）；
    // 纯 107 账号先完成 Slot 0 写入，随后执行 removeUnified 清理 Slot 1。
    let unified_action =
        resolve_unified_slot_action_for_host(account, active_exe_path, false, false);
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    if unified_action == UnifiedSlotAction::SaveUnified {
        sync_unified_app_keyring(account, active_exe_path, false, false)?;
    }

    // 2.2 双写同步：若经典版存储路径下存在 SQLite state.vscdb，执行数据库 Token 注入
    // 确保原生桌面端与扩展会话状态在所有 Antigravity 变体中保持严格一致 (Fixes #3829)
    let mut sqlite_injected = false;
    let mut sqlite_err_opt = None;
    let db_path_res = db::get_db_path(effective_target);
    match db_path_res {
        Ok(ref db_path) if db_path.exists() => {
            crate::modules::logger::log_info(&format!(
                "[Desktop] Detected existing SQLite DB at {:?} for classic target; performing dual-write.",
                db_path
            ));
            let backup_path = db_path.with_extension("vscdb.backup");
            let _ = fs::copy(db_path, &backup_path);
            match db::inject_token(
                db_path,
                &account.token.access_token,
                &account.token.refresh_token,
                account.token.expiry_timestamp,
                &account.email,
                account.token.is_gcp_tos,
                account.token.project_id.as_deref(),
                account.token.id_token.as_deref(),
                account.token.oauth_client_key.as_deref(),
                effective_target,
            ) {
                Ok(_) => {
                    sqlite_injected = true;
                    if let Some(ref profile) = account.device_profile {
                        let _ = db::write_service_machine_id(db_path, &profile.dev_device_id);
                    }
                }
                Err(e) => {
                    crate::modules::logger::log_warn(&format!(
                        "[Desktop] Failed to inject token into SQLite DB for classic: {}",
                        e
                    ));
                    sqlite_err_opt = Some(e);
                }
            }
        }
        Ok(ref db_path) => {
            if !use_keyring {
                sqlite_err_opt = Some(format!(
                    "SQLite database file not found at {:?} for legacy Antigravity (< 2.0.0)",
                    db_path
                ));
            }
        }
        Err(e) => {
            if !use_keyring {
                sqlite_err_opt = Some(e);
            }
        }
    }

    // 2.3 写入系统 Keychain/Keyring
    let mut keyring_err_opt = None;
    if use_keyring {
        if let Err(keyring_err) = write_to_system_keyring(account) {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Keyring write failed ({}) for classic.",
                keyring_err
            ));
            keyring_err_opt = Some(keyring_err);
        }
    }

    // 2.4 同步写入 Standalone / 语言服务原生降级凭据: ~/.gemini/jetski-standalone-oauth-token 与 oauth_creds.json
    // 消除经典款切号后客户端弹出“还需要登录认证”的问题 (Fixes #3829)
    if let Err(file_err) = write_to_file_credentials(account, FileCredentialTarget::HubDesktop) {
        crate::modules::logger::log_warn(&format!(
            "[Desktop] Warning: Failed to write file credentials for classic: {}",
            file_err
        ));
    }

    // 2.5 校验凭据写入状态：
    if use_keyring {
        // 若要求使用 Keyring 且 Keyring 写入失败，但在已成功注入本地 SQLite 数据库时降级允许切号继续；
        // 若两者均未成功则阻断切号流程
        if let Some(keyring_err) = keyring_err_opt {
            if !sqlite_injected {
                return Err(keyring_err);
            }
            crate::modules::logger::log_warn(
                "[Desktop] Keyring write failed, but SQLite DB was synchronized for classic; switch proceeding.",
            );
        }
    } else {
        // 旧版本 (< 2.0.0) 必须成功注入 SQLite
        if !sqlite_injected {
            return Err(sqlite_err_opt.unwrap_or_else(|| {
                "Failed to inject token into SQLite DB for legacy Antigravity (< 2.0.0)".to_string()
            }));
        }
    }

    // Slot 0 已确认落盘后再执行 removeUnified，确保失败前不销毁既有可用会话。
    if unified_action == UnifiedSlotAction::RemoveUnified {
        remove_unified_session();
    }
    clear_credential_user_scope();

    Ok(())
}

fn unified_marker_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|home| {
        home.join(".gemini")
            .join(crate::modules::credential_contract::UNIFIED_SESSION_MARKER)
    })
}

fn credential_user_scope_paths() -> Vec<std::path::PathBuf> {
    crate::modules::credential_contract::credential_user_scope_candidates(
        dirs::config_dir().as_deref(),
        dirs::data_dir().as_deref(),
    )
}

fn clear_credential_user_scope_paths(paths: &[std::path::PathBuf]) {
    for path in paths {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                crate::modules::logger::log_warn(&format!(
                    "[Desktop] Failed to inspect credential-user-scope {:?}: {}",
                    path, e
                ));
                continue;
            }
        };
        let res = if meta.file_type().is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        match res {
            Ok(()) => crate::modules::logger::log_info(&format!(
                "[Desktop] Cleared stale credential-user-scope at {:?}",
                path
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => crate::modules::logger::log_warn(&format!(
                "[Desktop] Failed to clear credential-user-scope {:?}: {}",
                path, e
            )),
        }
    }
}

fn clear_credential_user_scope() {
    clear_credential_user_scope_paths(&credential_user_scope_paths());
}

fn unified_classic_session_markers_exist() -> (bool, bool) {
    let marker = unified_marker_path().is_some_and(|p| p.is_file());
    let scope = credential_user_scope_paths().iter().any(|p| p.exists());
    (marker, scope)
}

fn requires_unified_classic_full_restart(
    effective_target: Option<&str>,
    is_ide: bool,
    version: Option<&str>,
    marker_exists: bool,
    scope_exists: bool,
) -> bool {
    if is_ide
        || matches!(
            effective_target,
            Some("ide" | "agy" | "acp" | "plugin" | "ide-plugin")
        )
    {
        return false;
    }

    // On the first 2.40+ switch the marker may not exist yet. The scope
    // directory alone is only a restart hint, never proof of a Unified grant.
    version
        .map(uses_unified_app_keyring)
        .unwrap_or(marker_exists || scope_exists)
}

fn execute_desktop_account_switch(
    app_handle: &tauri::AppHandle,
    account: &crate::models::Account,
    target_ide: Option<&str>,
    verified_wsl_scope: Option<crate::modules::wsl_sync::VerifiedWslSyncScope>,
) -> Result<(), String> {
    #[cfg(not(target_os = "windows"))]
    let _ = &verified_wsl_scope;
    crate::modules::logger::log_info(&format!(
        "[Desktop] Executing system switch for: {} (target_ide: {:?})",
        account.email, target_ide
    ));

    if target_ide == Some("agy") {
        let unified_action = resolve_unified_slot_action_for_host(account, None, false, true);
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if unified_action == UnifiedSlotAction::SaveUnified {
            sync_unified_app_keyring(account, None, false, true)?;
        }
        write_to_system_keyring(account)?;
        let _ = write_to_file_credentials(account, FileCredentialTarget::AgyCli);
        if unified_action == UnifiedSlotAction::RemoveUnified {
            remove_unified_session();
        }
        clear_credential_user_scope();
        // A successful write (or a file fallback) is not proof that the CLI
        // will read this account from the system credential store.
        let stored = read_from_system_keyring_only()?;
        let expected_rt = expected_refresh_token_for_active_slot(account);
        verify_agy_credentials(&expected_rt, &stored.refresh_token)?;

        if let Ok(storage_path) = device::get_storage_path(target_ide) {
            if let Some(ref profile) = account.device_profile {
                let _ = device::write_profile(&storage_path, profile);
            }
        }

        let is_running = process::is_process_running_by_name("agy");
        let msg = if is_running {
            format!(
                "Credentials for {} saved and verified. Running agy sessions may still use and write back their previous credentials.",
                account.email
            )
        } else {
            format!(
                "Credentials for {} saved and verified for the next CLI command.",
                account.email
            )
        };
        crate::modules::logger::log_info(&format!("[Notification] Antigravity CLI: {}", msg));
        let _ = crate::modules::tray::update_tray_menus(app_handle);

        return Ok(());
    }

    if is_acp_target(target_ide) {
        let killed = switch_acp_account(account)?;
        let msg = if killed > 0 {
            format!(
                "Credentials for {} saved and verified. Restarted {} running agy_acp_server process(es).",
                account.email, killed
            )
        } else {
            format!(
                "Credentials for {} saved and verified for the Antigravity IDE Plugin (ACP).",
                account.email
            )
        };
        crate::modules::logger::log_info(&format!(
            "[Notification] Antigravity IDE Plugin: {}",
            msg
        ));
        let _ = crate::modules::tray::update_tray_menus(app_handle);

        return Ok(());
    }

    // 1. 智能决策：判断目标是 Antigravity IDE (VS Code 定制版) 还是 Antigravity 经典版 (原生桌面端)
    let classic_running = process::is_antigravity_running(None);
    let ide_running = process::is_antigravity_running(Some("ide"));
    let classic_exe = process::get_antigravity_executable_path(Some("classic"));
    let ide_exe = process::get_antigravity_executable_path(Some("ide"));
    let ide_exe_str = ide_exe.as_ref().map(|p| p.to_string_lossy().to_string());

    let (is_ide, effective_target) = resolve_effective_target(
        target_ide,
        classic_running,
        ide_running,
        classic_exe.is_some(),
        ide_exe_str.as_deref(),
    );

    if is_ide {
        crate::modules::logger::log_info(
            "[Desktop] Determined target environment is Antigravity IDE, using IDE account switch logic.",
        );
    } else {
        crate::modules::logger::log_info(
            "[Desktop] Determined target environment is Antigravity classic, using classic account switch logic.",
        );
    }

    // 0. 在关闭外部进程前，预先快照捕获正在运行的客户端可执行文件路径与启动参数
    // 彻底防止杀死进程后由于安装在非标准路径而丢失路径导致启动失败 (Unable to start)
    let active_exe_path = process::get_antigravity_executable_path(effective_target);
    let active_args = process::get_args_from_running_process(effective_target);

    // Antigravity 2.40+ keeps the classic App session behind a unified credential scope.
    // Restart the host process on desktop platforms so the new process re-reads the account
    // state. The marker is only a process-mode signal; this does not attempt to decode or
    // overwrite client-owned safeStorage data.
    let (unified_marker_exists, credential_scope_exists) = unified_classic_session_markers_exist();
    let unified_classic_session = requires_unified_classic_full_restart(
        effective_target,
        is_ide,
        version::get_antigravity_version_with_path(effective_target, active_exe_path.as_deref())
            .ok()
            .map(|v| v.short_version)
            .as_deref(),
        unified_marker_exists,
        credential_scope_exists,
    );

    // 2. 决定切换模式（热切号 / 完整重启）并处理进程与凭据
    //
    //    · 热切号（原生经典版与 Antigravity IDE 统一支持，issue #3503 / issue #3637）：
    //      主窗口进程（无论是 Standalone 还是 VS Code 架构的 IDE）与后台 language_server/agy 解耦，
    //      只要客户端运行中且能定位到语言服务子进程，先将凭据双写至 SQLite/Keyring/本地文件，
    //      然后仅终止后台 language_server/agy 子进程。宿主内置的 supervisor 会在约 1.5~2 秒内原地
    //      重建子进程并重新挂载新凭据，完美保留主窗口和未保存内容，无需重启 IDE。
    //      顺序是**先写凭据 → 再杀子进程 →（best-effort）再补写一次**。
    //    · 完整重启 —— 客户端未运行、未定位到语言服务子进程或杀死/拉起失败：
    //      兜底保持「终止主进程 → 干净写入凭据 → 重新启动客户端」的稳健流程。
    let running = process::is_antigravity_running(effective_target);
    let mut hot_switch = false;
    let mut credentials_applied = false;
    let mut killed_subprocesses = Vec::new();

    // 只要目标客户端正在运行，统一优先尝试无感热切号
    if running && !unified_classic_session {
        apply_account_credentials(
            account,
            effective_target,
            is_ide,
            active_exe_path.as_deref(),
        )?;
        credentials_applied = true;

        // 热切号保障（Fixes #4026）：在终止 language_server 子进程前，
        // 验证文件级凭据回退（~/.gemini/jetski-standalone-oauth-token）已持久化到磁盘。
        // 背景：Linux D-Bus/Keyring 存在异步延迟（尤其是 Wayland/AppImage 沙箱），
        // 当 Keyring 在 10s 窗口内返回 has_token=false 时，前端 authActor 会切换到
        // signedOut 状态并将 URL 污染为 /onboarding?login=true，而 Electron 的
        // buildLsRestartWindowUrl 会将此污染 URL 传播给新启动的 language_server。
        // 通过确保文件凭据在杀死子进程前真实可读，supervisor 重建的 language_server
        // 始终能从文件回退路径获取 has_token=true，彻底阻断 URL 污染链。
        // 此验证不阻塞 macOS/Windows（它们的凭据路径始终同步可用）。
        ensure_file_credentials_flushed(account);

        match process::kill_language_server_subprocesses_and_get_pids(effective_target) {
            Ok(pids) if !pids.is_empty() => {
                hot_switch = true;
                let n = pids.len();
                killed_subprocesses = pids;
                crate::modules::logger::log_info(&format!(
                    "[Desktop] Hot switch: terminated {} language_server/agy subprocess(es) for {:?}; \
                     main window kept alive, supervisor will respawn the child with the new credentials.",
                    n, effective_target
                ));

                // 补写一次凭据（best-effort）：子进程已被终止，此时数据库不存在竞争写者，
                // 这次写入即为权威值 —— 用于覆盖"写凭据 → 杀子进程"这几十毫秒窗口内
                // 旧语言服务可能把旧 token 回写进 Keyring 的情况，
                // 确保 supervisor 约 2s 后重新拉起的子进程读到的一定是新凭据。
                // 失败只告警，不使整个切号失败：第一次写入已经就位。
                if let Err(e) = apply_account_credentials(
                    account,
                    effective_target,
                    is_ide,
                    active_exe_path.as_deref(),
                ) {
                    crate::modules::logger::log_warn(&format!(
                        "[Desktop] Hot switch: post-kill credential re-assert failed ({}); \
                         the pre-kill write is already in place, continuing.",
                        e
                    ));
                }
            }
            Ok(_) => crate::modules::logger::log_info(
                "[Desktop] Hot switch unavailable: no language_server subprocess found; falling back to full restart.",
            ),
            Err(e) => crate::modules::logger::log_warn(&format!(
                "[Desktop] Hot switch failed ({}); falling back to full restart.",
                e
            )),
        }
    }

    // Fail before closing a healthy client when its credential store is locked.
    // Never remove the active Slot 1 marker before closing a running client;
    // `apply_account_credentials` runs `removeUnified` only after exit & Slot 0 write.
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    if unified_classic_session && running && account.token.select_unified_channel().is_some() {
        sync_unified_app_keyring(account, active_exe_path.as_deref(), is_ide, false)?;
    }
    if (unified_classic_session || !hot_switch) && running {
        process::close_antigravity(20, effective_target)?;
        // 完整重启路径必须在彻底终止主进程之后重新断言写入凭据，
        // 消除外部客户端退出钩子在关机瞬间回写陈旧 Session Token 的竞态
        apply_account_credentials(
            account,
            effective_target,
            is_ide,
            active_exe_path.as_deref(),
        )?;
        credentials_applied = true;
    }
    if effective_target != target_ide
        && target_ide.is_some()
        && process::is_antigravity_running(target_ide)
    {
        process::close_antigravity(20, target_ide)?;
    }

    // 若此前从未写入凭据（例如客户端未处于运行状态）：此时写入凭据
    if !credentials_applied {
        apply_account_credentials(
            account,
            effective_target,
            is_ide,
            active_exe_path.as_deref(),
        )?;
    }

    // 3. 重启外部进程（优先使用预快照路径与启动参数）
    //    热切号路径下主窗口仍然存活：只需等 supervisor 把 language_server 拉起即可，
    //    绝不能再去启动一次主窗口（否则会变成双实例）。
    if hot_switch {
        if process::wait_for_language_server_respawn_excluding(
            effective_target,
            15,
            &killed_subprocesses,
        ) {
            #[cfg(target_os = "windows")]
            crate::modules::wsl_sync::sync_account_to_wsl_blocking_with_scope(
                account,
                std::time::Duration::from_secs(5),
                verified_wsl_scope.clone(),
            );
            crate::modules::logger::log_info(&format!(
                "[Desktop] Hot switch completed for {}: language_server respawned with the new credentials.",
                account.email
            ));
            let _ = crate::modules::tray::update_tray_menus(app_handle);
            return Ok(());
        }

        // 子进程迟迟未恢复 → 降级为完整重启，避免留下"窗口活着但 AI 引擎已死"的残状态
        crate::modules::logger::log_warn(
            "[Desktop] Hot switch degraded: language_server did not respawn within timeout; performing a full restart.",
        );
        process::close_antigravity(20, effective_target)?;
        // 彻底杀死主窗口后重新断言写入凭据，消除退出钩子回写旧 token
        let _ = apply_account_credentials(
            account,
            effective_target,
            is_ide,
            active_exe_path.as_deref(),
        );
    }

    // 在 Windows 宿主机重新拉起 IDE 之前先有界同步 WSL 凭据（Ref #4032），
    // 避免 Remote-WSL 窗口启动瞬间抢先连接并使用旧凭据。
    #[cfg(target_os = "windows")]
    crate::modules::wsl_sync::sync_account_to_wsl_blocking_with_scope(
        account,
        std::time::Duration::from_secs(5),
        verified_wsl_scope,
    );

    if let Err(e) = process::start_antigravity_with_fallback_path(
        effective_target,
        active_exe_path.as_deref(),
        active_args.as_deref(),
    ) {
        // 若切号前外部客户端原本就没有处于运行状态，且启动失败原因是找不到客户端可执行文件
        // （例如纯反代服务模式、未安装 GUI 客户端或无头环境）：
        // 此时凭据和配置已经写入成功，降级处理并记录信息，避免让整个切号操作报错中断。
        if !running && process::is_client_executable_missing(&e) {
            crate::modules::logger::log_info(
                "[Desktop] Client executable not found and was not running before switch; credentials applied successfully.",
            );
        } else {
            return Err(e);
        }
    }

    // 4. 更新托盘
    let _ = crate::modules::tray::update_tray_menus(app_handle);

    Ok(())
}

impl SystemIntegration for DesktopIntegration {
    async fn on_account_switch(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
    ) -> Result<(), String> {
        self.on_account_switch_with_wsl_scope(account, target_ide, None)
            .await
    }

    async fn on_account_switch_with_wsl_scope(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
        verified_wsl_scope: Option<crate::modules::wsl_sync::VerifiedWslSyncScope>,
    ) -> Result<(), String> {
        let app_handle = self.app_handle.clone();
        let account_owned = account.clone();
        let target_owned = target_ide.map(str::to_string);

        tokio::task::spawn_blocking(move || {
            execute_desktop_account_switch(
                &app_handle,
                &account_owned,
                target_owned.as_deref(),
                verified_wsl_scope,
            )
        })
        .await
        .map_err(|e| format!("Account switch blocking task failed: {}", e))?
    }

    fn update_tray(&self) {
        let _ = crate::modules::tray::update_tray_menus(&self.app_handle);
    }

    fn show_notification(&self, title: &str, body: &str) {
        // 使用 tauri-plugin-dialog 或原生通知（此处简化）
        crate::modules::logger::log_info(&format!("[Notification] {}: {}", title, body));
    }

    fn handles_wsl_sync(&self, target_ide: Option<&str>) -> bool {
        desktop_handles_wsl_sync(target_ide)
    }
}

fn uses_unified_app_keyring(version: &str) -> bool {
    version::compare_version(version, "2.40.0") != std::cmp::Ordering::Less
}

/// Minimum verified `agy` CLI version embedding `slottedTokenStorage` (observed on 1.6.1).
const MIN_UNIFIED_AGY_VERSION: &str = "1.6.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnifiedSlotAction {
    /// Target account holds an `884` grant and host supports `slottedTokenStorage`.
    SaveUnified,
    /// Target account only holds a legacy `107` grant; remove Slot 1 marker, file, and keyring item.
    RemoveUnified,
    /// Pre-2.40 host without an existing unified session marker; leave Slot 1 untouched.
    Noop,
}

fn resolve_unified_slot_action(
    has_unified_grant: bool,
    host_uses_unified: Option<bool>,
    marker_exists: bool,
) -> UnifiedSlotAction {
    if has_unified_grant {
        if host_uses_unified.unwrap_or(marker_exists) {
            UnifiedSlotAction::SaveUnified
        } else {
            UnifiedSlotAction::Noop
        }
    } else if marker_exists || host_uses_unified == Some(true) {
        UnifiedSlotAction::RemoveUnified
    } else {
        UnifiedSlotAction::Noop
    }
}

fn read_agy_cli_version_from_file(version_file: &std::path::Path) -> Option<String> {
    let raw = fs::read_to_string(version_file).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn detect_slotted_host_uses_unified(
    active_exe_path: Option<&std::path::Path>,
    is_ide: bool,
    is_agy_cli: bool,
) -> Option<bool> {
    if is_ide || is_agy_cli {
        if let Some(home) = dirs::home_dir() {
            if let Some(ver) =
                read_agy_cli_version_from_file(&home.join(".gemini/bin/agy.version.json"))
            {
                return Some(
                    version::compare_version(&ver, MIN_UNIFIED_AGY_VERSION)
                        != std::cmp::Ordering::Less,
                );
            }
        }
    }
    let classic_path = active_exe_path.filter(|p| !process::is_antigravity_ide_path(p));
    version::get_antigravity_version_with_path(Some("classic"), classic_path)
        .ok()
        .map(|v| uses_unified_app_keyring(&v.short_version))
}

fn resolve_unified_slot_action_for_host(
    account: &crate::models::Account,
    active_exe_path: Option<&std::path::Path>,
    is_ide: bool,
    is_agy_cli: bool,
) -> UnifiedSlotAction {
    let marker_exists = unified_marker_path().is_some_and(|p| p.is_file());
    let host_uses_unified = detect_slotted_host_uses_unified(active_exe_path, is_ide, is_agy_cli);
    let has_unified_grant = account.token.select_unified_channel().is_some();
    resolve_unified_slot_action(has_unified_grant, host_uses_unified, marker_exists)
}

/// Returns the refresh token expected in the currently active keyring slot after switching.
fn expected_refresh_token_for_active_slot(account: &crate::models::Account) -> String {
    let marker_exists = unified_marker_path().is_some_and(|p| p.is_file());
    if marker_exists {
        if let Some((_, ch)) = account.token.select_unified_channel() {
            return ch.refresh_token;
        }
    }
    account.token.refresh_token.clone()
}

fn remove_file_if_exists(path: &std::path::Path, label: &str) {
    match fs::remove_file(path) {
        Ok(()) => {
            crate::modules::logger::log_info(&format!("[Desktop] Removed {} at {:?}", label, path))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => crate::modules::logger::log_warn(&format!(
            "[Desktop] Failed to remove {} at {:?}: {}",
            label, path, e
        )),
    }
}

/// Mirror native `slottedTokenStorage.removeUnified`:
/// 1. Delete `antigravity-unified-session` first so clients immediately route to Slot 0;
/// 2. Delete `jetski-standalone-oauth-token-unified`;
/// 3. Delete `gemini:antigravity-unified` from the system keyring (non-fatal warning on error).
fn remove_unified_session_at(
    gemini_dir: &std::path::Path,
    delete_keyring: impl FnOnce() -> Result<(), String>,
) {
    use crate::modules::credential_contract::{
        UNIFIED_SESSION_MARKER, UNIFIED_STANDALONE_TOKEN_FILE,
    };
    remove_file_if_exists(
        &gemini_dir.join(UNIFIED_SESSION_MARKER),
        "Unified session marker",
    );
    remove_file_if_exists(
        &gemini_dir.join(UNIFIED_STANDALONE_TOKEN_FILE),
        "Unified standalone token file",
    );
    if let Err(err) = delete_keyring() {
        crate::modules::logger::log_warn(&format!(
            "[Desktop] Failed to delete Unified keyring entry during removeUnified (marker already cleared): {}",
            err
        ));
    }
}

fn remove_unified_session() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    remove_unified_session_at(&home.join(".gemini"), || {
        #[cfg(target_os = "windows")]
        let res = delete_unified_app_keyring_windows();
        #[cfg(target_os = "macos")]
        let res = delete_unified_app_keyring_in(None);
        #[cfg(target_os = "linux")]
        let res = unified_linux::clear();
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        let res = Ok(());
        res
    });
}

fn sync_unified_session(
    marker: &std::path::Path,
    host_uses_unified: Option<bool>,
    sync: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let exists = match marker.symlink_metadata() {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => return Err("Invalid Unified session marker".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("Cannot inspect Unified session marker: {e}")),
    };
    if !host_uses_unified.unwrap_or(exists) {
        return Ok(());
    }
    if !exists {
        let parent = marker.parent().ok_or("Missing Unified session directory")?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create Unified session directory: {e}"))?;
    }
    // A denied/locked store or failed verification must never activate a
    // session. Publish the marker last and never truncate an existing one.
    sync()?;
    if !exists {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
        {
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && marker.symlink_metadata().is_ok_and(|m| m.is_file()) => {}
            Err(e) => return Err(format!("Cannot create Unified session marker: {e}")),
        }
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn unified_app_payload(
    raw: &str,
    account: &crate::models::Account,
    macos: bool,
) -> Result<String, String> {
    let (decoded, was_wrapped) = crate::modules::credential_contract::decode_keyring_payload(raw)?;
    let encoded = macos && was_wrapped;
    let mut value: serde_json::Value = serde_json::from_str(&decoded)
        .map_err(|e| format!("Unified credential is not valid JSON: {}", e))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| "Unified credential is not an object".to_string())?;
    let token = object
        .get_mut("token")
        .and_then(|v| v.as_object_mut())
        .ok_or_else(|| "Unified credential has no token object".to_string())?;
    // Non-negotiable invariant (Ref #4431):
    // Slot 1 MUST ONLY store an `884` Unified/GCP grant. Never fall back to a `107` primary token.
    let (selected_key, selected) = account
        .token
        .select_unified_channel()
        .ok_or_else(|| "Account does not hold a Unified (884) credential".to_string())?;
    tracing::debug!(
        target: "account_channels",
        "[channels] unified payload key={} is_gcp_tos={} remaining={}",
        selected_key,
        selected.is_gcp_tos,
        selected.expiry_timestamp - chrono::Utc::now().timestamp()
    );
    if selected.refresh_token.trim().is_empty() || selected.access_token.trim().is_empty() {
        return Err("Incomplete Unified credentials".into());
    }
    let raw_expiry = selected.expiry_timestamp;
    let expiry = if raw_expiry > 10_000_000_000 {
        raw_expiry / 1000
    } else {
        raw_expiry
    };
    let expiry = chrono::DateTime::from_timestamp(expiry, 0)
        .ok_or_else(|| "Invalid token expiry".to_string())?
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    token.insert("access_token".into(), selected.access_token.clone().into());
    token.insert(
        "refresh_token".into(),
        selected.refresh_token.clone().into(),
    );
    token.insert("token_type".into(), "Bearer".into());
    token.insert("expiry".into(), expiry.into());
    token.insert("expires_in".into(), selected.expires_in.into());
    object.insert("id_token_email".into(), account.email.clone().into());
    object.insert(
        "id_token".into(),
        serde_json::to_value(&selected.id_token)
            .map_err(|e| format!("Failed to serialize id_token: {}", e))?,
    );
    object.insert("unified".into(), serde_json::Value::Bool(true));
    let json = serde_json::to_string(&value)
        .map_err(|e| format!("Failed to serialize unified credential: {}", e))?;
    Ok(crate::modules::credential_contract::encode_keyring_payload(
        &json, encoded,
    ))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn credential_command_output(
    mut command: Command,
    input: Option<&[u8]>,
) -> Result<std::process::Output, String> {
    use std::io::{Read, Write};
    use std::process::{Output, Stdio};
    let timeout = Duration::from_secs(10);
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start system credential utility: {e}"))?;
    let start = Instant::now();
    // Drain pipes concurrently so a blocked prompt or a large record cannot
    // bypass the timeout. Only kill our own unreaped child, never a saved PID.
    let read = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
    };
    let out = read(Box::new(child.stdout.take().unwrap()));
    let err = read(Box::new(child.stderr.take().unwrap()));
    let writer = child.stdin.take().zip(input).map(|(mut pipe, value)| {
        let bytes = value.to_owned();
        std::thread::spawn(move || pipe.write_all(&bytes))
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(e) => format!("Cannot wait for credential utility: {e}"),
                    _ => "System credential operation timed out".into(),
                });
            }
        }
    };
    while !out.is_finished()
        || !err.is_finished()
        || writer.as_ref().is_some_and(|w| !w.is_finished())
    {
        if start.elapsed() >= timeout {
            return Err("Credential utility pipe timed out".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some(writer) = writer {
        writer
            .join()
            .map_err(|_| "Credential utility input thread failed")?
            .map_err(|e| format!("Credential utility input failed: {e}"))?;
    }
    let collect = |handle: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| {
        handle
            .join()
            .map_err(|_| "Credential utility output thread failed")?
            .map_err(|e| format!("Credential utility output failed: {e}"))
    };
    Ok(Output {
        status,
        stdout: collect(out)?,
        stderr: collect(err)?,
    })
}

#[cfg(any(target_os = "linux", test))]
mod unified_linux_args {
    // Do not conflate the legacy CLI item with the Unified desktop item.
    pub(super) const ATTRIBUTES: [&str; 4] =
        ["service", "gemini", "username", "antigravity-unified"];
    // [FIX #4364] Align with legacy #3418: agy CLI reads unified tokens strictly from
    // the `login` collection when both `login` and `Default` exist in Secret Service.
    pub(super) const LOGIN_COLLECTION: &str =
        crate::modules::credential_contract::LINUX_LOGIN_COLLECTION;

    pub(super) fn store_args(collection: Option<&str>) -> Vec<String> {
        crate::modules::credential_contract::linux_secret_tool_store_args(
            collection,
            "Password for 'antigravity-unified' on 'gemini'",
            "Antigravity Unified",
            &ATTRIBUTES,
        )
    }

    pub(super) fn lookup_args() -> Vec<String> {
        crate::modules::credential_contract::linux_secret_tool_lookup_args(&ATTRIBUTES)
    }

    pub(super) fn clear_args() -> Vec<String> {
        crate::modules::credential_contract::linux_secret_tool_clear_args(&ATTRIBUTES)
    }

    pub(super) fn store_with_fallback<F>(
        value: &str,
        mut write_collection: F,
    ) -> Result<Option<String>, String>
    where
        F: FnMut(Option<&str>, &str) -> Result<(), String>,
    {
        let login_res = write_collection(Some(LOGIN_COLLECTION), value);
        let default_res = write_collection(None, value);
        if login_res.is_err() && default_res.is_err() {
            return Err(login_res.unwrap_err());
        }
        Ok(login_res.err())
    }
}

#[cfg(target_os = "linux")]
mod unified_linux {
    use super::{credential_command_output, unified_linux_args, Command};

    fn store_in_collection(collection: Option<&str>, value: &str) -> Result<(), String> {
        let mut cmd = Command::new("secret-tool");
        cmd.args(unified_linux_args::store_args(collection));
        let out = credential_command_output(cmd, Some(value.as_bytes()))?;
        if !out.status.success() {
            return Err(format!(
                "Unified Secret Service write failed ({:?})",
                out.status.code()
            ));
        }
        Ok(())
    }

    pub(super) fn lookup() -> Result<Option<String>, String> {
        let mut cmd = Command::new("secret-tool");
        cmd.args(unified_linux_args::lookup_args());
        let out = credential_command_output(cmd, None)?;
        if out.status.success() {
            return String::from_utf8(out.stdout)
                .map(Some)
                .map_err(|_| "Unified Secret Service record is not UTF-8".into());
        }
        // Stricter than passive status detection: only a clean miss allows creation.
        if out.status.code() == Some(1) && out.stdout.is_empty() && out.stderr.is_empty() {
            return Ok(None);
        }
        Err(format!(
            "Unified lookup failed ({:?}); check Secret Service and D-Bus",
            out.status.code()
        ))
    }

    pub(super) fn store(value: &str) -> Result<(), String> {
        if let Some(err) = unified_linux_args::store_with_fallback(value, store_in_collection)? {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Failed to write unified credential to 'login' collection, wrote default collection: {err}"
            ));
        }
        Ok(())
    }

    pub(super) fn clear() -> Result<(), String> {
        let mut cmd = Command::new("secret-tool");
        cmd.args(unified_linux_args::clear_args());
        let out = credential_command_output(cmd, None)?;
        if out.status.success() {
            return Ok(());
        }
        if out.status.code() == Some(1) && out.stderr.is_empty() {
            return Ok(());
        }
        Err(format!(
            "Unified Secret Service clear failed ({:?})",
            out.status.code()
        ))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn build_new_unified_keyring_template(
    account: &crate::models::Account,
    selected_key: &str,
    selected: &crate::models::token::ChannelToken,
    macos: bool,
) -> String {
    let mut obj = serde_json::Map::new();
    // Only stamp `auth_method: "consumer"` for consumer Unified grants.
    // For `antigravity_gcp` / `is_gcp_tos == true`, omit `auth_method` on fresh templates
    // rather than fabricating an unverified enum literal (existing items keep their value).
    if !selected.is_gcp_tos && selected_key != crate::modules::oauth::BUILTIN_GCP_CLIENT_KEY {
        obj.insert("auth_method".into(), serde_json::json!("consumer"));
    }
    obj.insert("unified".into(), serde_json::json!(true));
    obj.insert("id_token_email".into(), serde_json::json!(account.email));
    obj.insert("token".into(), serde_json::json!({}));
    let template = serde_json::Value::Object(obj).to_string();
    crate::modules::credential_contract::encode_keyring_payload(&template, macos)
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn sync_unified_with<F, W>(
    account: &crate::models::Account,
    macos: bool,
    read: F,
    write: W,
) -> Result<(), String>
where
    F: Fn() -> Result<Option<String>, String>,
    W: Fn(&str, bool) -> Result<(), String>,
{
    let (selected_key, selected) = account
        .token
        .select_unified_channel()
        .ok_or_else(|| "Account does not hold a Unified (884) credential".to_string())?;
    // Only an authoritative missing-item result permits creation. Decode
    // historical wrapped records on all platforms but never write a wrapper
    // to Windows Credential Manager or Linux Secret Service (#4354).
    let existing = read()?;
    let existed = existing.is_some();
    let old = existing.unwrap_or_else(|| {
        build_new_unified_keyring_template(account, selected_key, &selected, macos)
    });
    let updated = unified_app_payload(&old, account, macos)
        .map_err(|e| format!("Unsupported unified credential format: {}", e))?;
    if old.trim() != updated {
        write(&updated, existed)?;
    }
    let actual = read()?
        .ok_or_else(|| "Unified Keychain credential disappeared after writing".to_string())?;
    if actual.trim() != updated {
        return Err("Unified Keychain credential verification failed".to_string());
    }
    tracing::debug!(target: "account_channels", "[channels] unified write verified (existed={})", existed);
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn sync_unified_app_keyring(
    account: &crate::models::Account,
    active_exe_path: Option<&std::path::Path>,
    is_ide: bool,
    is_agy_cli: bool,
) -> Result<(), String> {
    if account.token.select_unified_channel().is_none() {
        return Ok(());
    }
    let marker = unified_marker_path().ok_or("Cannot resolve Unified session home")?;
    let host_uses_unified =
        detect_slotted_host_uses_unified(active_exe_path, is_ide, is_agy_cli).or(Some(true));
    sync_unified_session(&marker, host_uses_unified, || {
        #[cfg(target_os = "windows")]
        let res = sync_unified_app_keyring_windows(account);
        #[cfg(target_os = "macos")]
        let res = sync_unified_app_keyring_in(account, None);
        #[cfg(target_os = "linux")]
        let res = sync_unified_with(account, false, unified_linux::lookup, |val, _| {
            unified_linux::store(val)
        });
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        invalidate_system_keychain_cache(
            crate::modules::credential_contract::KEYRING_SERVICE,
            crate::modules::credential_contract::UNIFIED_KEYRING_ACCOUNT,
        );
        res?;
        // Write Slot 1 file fallback before flipping the session marker.
        if let Some(gemini_dir) = marker.parent() {
            if let Err(err) = write_unified_standalone_token_to_dir(gemini_dir, account) {
                crate::modules::logger::log_warn(&format!(
                    "[Desktop] Failed to write Unified standalone token fallback: {}",
                    err
                ));
            }
        }
        Ok(())
    })
}

#[cfg(target_os = "windows")]
fn sync_unified_app_keyring_windows(account: &crate::models::Account) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: i32 = 1168;

    #[repr(C)]
    struct FILETIME {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct CREDENTIALW {
        flags: u32,
        cred_type: u32,
        target_name: *const u16,
        comment: *const u16,
        last_written: FILETIME,
        credential_blob_size: u32,
        credential_blob: *const u8,
        persist: u32,
        attribute_count: u32,
        attributes: *const std::ffi::c_void,
        target_alias: *const u16,
        user_name: *const u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(
            target_name: *const u16,
            type_: u32,
            flags: u32,
            credential: *mut *mut CREDENTIALW,
        ) -> i32;
        fn CredWriteW(credential: *const CREDENTIALW, flags: u32) -> i32;
        fn CredFree(buffer: *mut std::ffi::c_void);
    }

    let target = "gemini:antigravity-unified";
    let user = "antigravity-unified";
    let target_wide: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let user_wide: Vec<u16> = std::ffi::OsStr::new(user)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let read = || -> Result<Option<String>, String> {
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
                return Ok(None);
            }
            return Err(format!("Cannot read unified Windows credential: {}", err));
        }
        if cred_ptr.is_null() {
            return Ok(None);
        }
        let result = unsafe {
            let cred = &*cred_ptr;
            let bytes = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
            };
            String::from_utf8(bytes.to_vec())
                .map_err(|e| format!("Unified Windows credential is not valid UTF-8: {}", e))
        };
        unsafe {
            CredFree(cred_ptr as *mut std::ffi::c_void);
        }
        result.map(Some)
    };

    let write = |value: &str, _existed: bool| -> Result<(), String> {
        let secret = value.as_bytes();
        let cred = CREDENTIALW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_wide.as_ptr(),
            comment: ptr::null(),
            last_written: FILETIME {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            credential_blob_size: secret.len() as u32,
            credential_blob: secret.as_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null(),
            target_alias: ptr::null(),
            user_name: user_wide.as_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("Cannot update unified Windows credential: {}", err));
        }
        Ok(())
    };

    sync_unified_with(account, false, read, write)
}

#[cfg(target_os = "windows")]
fn delete_windows_generic_credential(target: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    const CRED_TYPE_GENERIC: u32 = 1;
    const ERROR_NOT_FOUND: i32 = 1168;

    #[link(name = "advapi32")]
    extern "system" {
        fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
    }

    let target_wide: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
            return Ok(());
        }
        return Err(format!(
            "Cannot delete Windows credential '{}': {}",
            target, err
        ));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn delete_unified_app_keyring_windows() -> Result<(), String> {
    delete_windows_generic_credential("gemini:antigravity-unified")?;
    if let Err(err) = delete_windows_generic_credential("gemini:credential-user-scope") {
        crate::modules::logger::log_warn(&format!(
            "[Desktop] Best-effort credential-user-scope keyring cleanup warning: {}",
            err
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn sync_unified_app_keyring_in(
    account: &crate::models::Account,
    keychain: Option<&std::path::Path>,
) -> Result<(), String> {
    use crate::modules::credential_contract::{KEYRING_SERVICE, UNIFIED_KEYRING_ACCOUNT};

    let read = || -> Result<Option<String>, String> {
        let mut cmd = std::process::Command::new("security");
        cmd.args([
            "find-generic-password",
            "-s",
            KEYRING_SERVICE,
            "-a",
            UNIFIED_KEYRING_ACCOUNT,
            "-w",
        ]);
        if let Some(path) = keychain {
            cmd.arg(path);
        }
        let output = credential_command_output(cmd, None)?;
        if output.status.success() {
            return String::from_utf8(output.stdout)
                .map(Some)
                .map_err(|e| format!("Unified Keychain credential is not UTF-8: {}", e));
        }
        if output.status.code() == Some(44) {
            return Ok(None);
        }
        Err(format!(
            "Cannot read unified Keychain credential (status {:?})",
            output.status.code()
        ))
    };
    let write = |value: &str, existed: bool| -> Result<(), String> {
        // Creating a brand-new item without `-A` (or unrestricted `SecAccessRef`) locks its
        // ACL to `/usr/bin/security`, causing the signed `language_server` / `agy` binary to
        // be rejected and fall back to file storage. Updating an existing item keeps `-U`
        // without changing ACLs to avoid `SSKey::changeAcl` prompts/deadlocks (Ref #4431).
        if !existed && keychain.is_none() {
            return write_macos_keychain_generic_password(
                KEYRING_SERVICE,
                UNIFIED_KEYRING_ACCOUNT,
                value,
            );
        }
        let escaped = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\r', "")
            .replace('\n', "");
        let path = keychain
            .map(|p| {
                format!(
                    " \"{}\"",
                    p.to_string_lossy()
                        .replace('\\', "\\\\")
                        .replace('"', "\\\"")
                )
            })
            .unwrap_or_default();
        let mode_flag = if existed { "-U " } else { "" };
        let acl_flag = if existed { "" } else { " -A" };
        let input = format!(
            "add-generic-password {}-s \"{}\" -a \"{}\" -w \"{}\"{}{}\n",
            mode_flag, KEYRING_SERVICE, UNIFIED_KEYRING_ACCOUNT, escaped, acl_flag, path
        );
        let mut cmd = std::process::Command::new("security");
        cmd.arg("-i");
        let output = credential_command_output(cmd, Some(input.as_bytes()))?;
        if !output.status.success() {
            return Err(format!(
                "Cannot update unified Keychain credential (status {:?})",
                output.status.code()
            ));
        }
        Ok(())
    };
    sync_unified_with(account, true, read, write)
}

#[cfg(target_os = "macos")]
fn delete_unified_app_keyring_in(keychain: Option<&std::path::Path>) -> Result<(), String> {
    use crate::modules::credential_contract::{KEYRING_SERVICE, UNIFIED_KEYRING_ACCOUNT};

    if let Some(path) = keychain {
        let mut cmd = std::process::Command::new("security");
        cmd.args([
            "delete-generic-password",
            "-s",
            KEYRING_SERVICE,
            "-a",
            UNIFIED_KEYRING_ACCOUNT,
        ])
        .arg(path);
        let output = credential_command_output(cmd, None)?;
        if output.status.success() || output.status.code() == Some(44) {
            return Ok(());
        }
        return Err(format!(
            "Cannot delete unified Keychain credential (status {:?})",
            output.status.code()
        ));
    }

    let deleted_or_absent = macos_keychain_ffi::delete_generic_password_silent(
        KEYRING_SERVICE,
        UNIFIED_KEYRING_ACCOUNT,
    );
    if !deleted_or_absent
        && macos_keychain_ffi::can_read_via_security_cli_without_prompt(
            KEYRING_SERVICE,
            UNIFIED_KEYRING_ACCOUNT,
        )
    {
        let mut cmd = Command::new("/usr/bin/security");
        cmd.args([
            "delete-generic-password",
            "-s",
            KEYRING_SERVICE,
            "-a",
            UNIFIED_KEYRING_ACCOUNT,
        ]);
        let output = credential_command_output(cmd, None)?;
        invalidate_system_keychain_cache(KEYRING_SERVICE, UNIFIED_KEYRING_ACCOUNT);
        if output.status.success() || output.status.code() == Some(44) {
            return Ok(());
        }
        return Err(format!(
            "Cannot delete unified Keychain credential (status {:?})",
            output.status.code()
        ));
    }
    invalidate_system_keychain_cache(KEYRING_SERVICE, UNIFIED_KEYRING_ACCOUNT);
    Ok(())
}

pub(crate) fn write_to_system_keyring(account: &crate::models::Account) -> Result<(), String> {
    // 1. 构建 Token 的 JSON Payload，并将过期时间戳格式化为符合 RFC3339 的带微秒格式
    let expiry_secs = if account.token.expiry_timestamp > 10_000_000_000 {
        account.token.expiry_timestamp / 1000
    } else {
        account.token.expiry_timestamp
    };
    let expiry_datetime =
        chrono::DateTime::from_timestamp(expiry_secs, 0).unwrap_or_else(|| chrono::Utc::now());
    let expiry_str = expiry_datetime.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);

    #[derive(serde::Serialize)]
    struct KeyringTokenDetails {
        access_token: String,
        token_type: String,
        refresh_token: String,
        expiry: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        expires_in: Option<i64>,
    }

    #[derive(serde::Serialize)]
    struct KeyringPayload {
        token: KeyringTokenDetails,
        auth_method: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        id_token_email: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        id_token: Option<String>,
    }

    let payload_json = serde_json::to_string(&KeyringPayload {
        token: KeyringTokenDetails {
            access_token: account.token.access_token.clone(),
            token_type: "Bearer".to_string(),
            refresh_token: account.token.refresh_token.clone(),
            expiry: expiry_str,
            expires_in: Some(3599),
        },
        auth_method: "consumer".to_string(),
        id_token_email: Some(account.email.clone()),
        id_token: account.token.id_token.clone(),
    })
    .map_err(|e| format!("Failed to serialize keyring JSON: {}", e))?;

    crate::modules::logger::log_info(&format!(
        "[Desktop] Writing token to system credential store for: {}",
        account.email
    ));

    // 2. 跨平台凭据注入
    #[cfg(target_os = "macos")]
    {
        let full_keyring_value =
            crate::modules::credential_contract::encode_keyring_payload(&payload_json, true);

        // 2.1 macOS Keychain Access (via native Security.framework FFI so tokens never hit argv or 4KB stdin limits)
        write_macos_keychain_generic_password("gemini", "antigravity", &full_keyring_value)?;
    }

    #[cfg(target_os = "windows")]
    {
        // 2.2 Windows Credential Manager direct Win32 API calls to write raw UTF-8 bytes
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;

        #[repr(C)]
        struct FILETIME {
            dw_low_date_time: u32,
            dw_high_date_time: u32,
        }

        #[repr(C)]
        struct CREDENTIALW {
            flags: u32,
            cred_type: u32,
            target_name: *const u16,
            comment: *const u16,
            last_written: FILETIME,
            credential_blob_size: u32,
            credential_blob: *const u8,
            persist: u32,
            attribute_count: u32,
            attributes: *const std::ffi::c_void,
            target_alias: *const u16,
            user_name: *const u16,
        }

        #[link(name = "advapi32")]
        extern "system" {
            fn CredWriteW(credential: *const CREDENTIALW, flags: u32) -> i32;
            fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
        }

        let target = "gemini:antigravity";
        let user = "antigravity";
        let secret = payload_json.as_bytes();

        let target_wide: Vec<u16> = std::ffi::OsStr::new(target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let user_wide: Vec<u16> = std::ffi::OsStr::new(user)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let cred = CREDENTIALW {
            flags: 0,
            cred_type: 1, // CRED_TYPE_GENERIC
            target_name: target_wide.as_ptr(),
            comment: ptr::null(),
            last_written: FILETIME {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            credential_blob_size: secret.len() as u32,
            credential_blob: secret.as_ptr(),
            persist: 2, // CRED_PERSIST_LOCAL_MACHINE
            attribute_count: 0,
            attributes: ptr::null(),
            target_alias: ptr::null(),
            user_name: user_wide.as_ptr(),
        };

        unsafe {
            // Delete first to ensure we write clean
            let _ = CredDeleteW(target_wide.as_ptr(), 1, 0);

            let res = CredWriteW(&cred, 0);
            if res == 0 {
                let err = std::io::Error::last_os_error();
                return Err(format!("Windows CredWriteW failed: {}", err));
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        // 2.3 Linux Secret Service API
        // [FIX #3418] 在 Linux GNOME 环境下，Secret Service 往往同时存在 'login' 集合与 'default' 集合。
        // agy CLI 读取凭据时严格从 'login' 集合检索。若未指定 --collection，secret-tool 会写入 default 集合，
        // 导致两个集合内容分叉，agy 持续读取到 login 集合中的旧账号。
        // 此处封装辅助函数：优先写入 login 集合，同时确保与 default 集合同步。
        use std::io::Write;
        use std::sync::mpsc;

        let store_to_collection = |collection_opt: Option<&str>,
                                   payload: &[u8]|
         -> Result<(), String> {
            let mut cmd = Command::new("secret-tool");
            cmd.args(
                crate::modules::credential_contract::linux_secret_tool_store_args(
                    collection_opt,
                    "Password for 'antigravity' on 'gemini'",
                    "gemini",
                    &["service", "gemini", "username", "antigravity"],
                ),
            );
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        return Err(
                            "Linux Secret Service utility 'secret-tool' not found (未检测到 secret-tool 工具)。\n\
                             Please install libsecret-tools to enable Keyring credential storage:\n\
                             • Ubuntu / Debian: sudo apt install -y libsecret-tools\n\
                             • Fedora / RHEL: sudo dnf install -y libsecret\n\
                             • Arch Linux: sudo pacman -S libsecret"
                                .to_string(),
                        );
                    }
                    return Err(format!("Failed to spawn secret-tool: {}", e));
                }
            };

            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(payload)
                    .map_err(|e| format!("Failed to write to secret-tool stdin: {}", e))?;
            }

            let child_pid = child.id();
            let (tx, rx) = mpsc::channel::<Result<std::process::Output, std::io::Error>>();
            std::thread::spawn(move || {
                let _ = tx.send(child.wait_with_output());
            });

            let output = match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(result) => {
                    result.map_err(|e| format!("Failed to wait for secret-tool: {}", e))?
                }
                Err(_) => {
                    let _ = Command::new("kill")
                        .args(["-9", &child_pid.to_string()])
                        .output();
                    crate::modules::logger::log_error(
                        "[Desktop] secret-tool store blocked for >10s — D-Bus session bus unreachable.",
                    );
                    return Err(
                        "Keyring write timed out (10s). The D-Bus session bus is not reachable from this process."
                            .to_string(),
                    );
                }
            };

            if !output.status.success() {
                let err_msg = String::from_utf8_lossy(&output.stderr);
                return Err(format!("Linux secret-tool failed: {}", err_msg.trim()));
            }

            Ok(())
        };

        // 1. 优先尝试写入 'login' 集合（agy CLI 所需）
        let login_res = store_to_collection(
            Some(crate::modules::credential_contract::LINUX_LOGIN_COLLECTION),
            payload_json.as_bytes(),
        );

        // 2. 同时写入默认集合（保证其他依赖 default collection 的系统工具也能读取）
        let default_res = store_to_collection(None, payload_json.as_bytes());

        // 尝试优先同步写入本地文件凭据 (~/.gemini/oauth_creds.json)
        let _ = write_to_file_credentials(account, FileCredentialTarget::Shared);

        // Regardless of write outcome, clear any cached lookup so subsequent reads re-probe Secret Service.
        invalidate_system_keychain_cache("gemini", "antigravity");

        // 若两者均失败，则返回错误；若至少一个成功，则记录并继续
        if login_res.is_err() && default_res.is_err() {
            return Err(login_res.unwrap_err());
        } else if let Err(e) = login_res {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Failed to write token to 'login' collection, falling back to default collection: {}",
                e
            ));
        } else {
            crate::modules::logger::log_info(
                "[Desktop] Successfully synced credential to Secret Service 'login' collection.",
            );
        }
    }

    crate::modules::logger::log_info(
        "[Desktop] Successfully wrote token to system credential store.",
    );

    // 同步写入 ~/.gemini/ 目录下的文件凭据，兼容 SSH 会话、容器环境和无 Keyring/D-Bus 场景
    if let Err(e) = write_to_file_credentials(account, FileCredentialTarget::Shared) {
        crate::modules::logger::log_warn(&format!("[Desktop] File credential sync warning: {}", e));
    }

    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileCredentialTarget {
    // System keyring fallback and WSL sync also run for other switch targets.
    Shared,
    HubDesktop,
    AgyCli,
    WslCompanions,
}

pub(crate) fn serialize_standalone_credentials(
    account: &crate::models::Account,
) -> Result<Vec<u8>, String> {
    let expiry_secs = if account.token.expiry_timestamp > 10_000_000_000 {
        account.token.expiry_timestamp / 1000
    } else {
        account.token.expiry_timestamp
    };
    let expiry = chrono::DateTime::from_timestamp(expiry_secs, 0)
        .unwrap_or_else(|| chrono::Utc::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let mut payload = serde_json::json!({
        "token": {
            "access_token": account.token.access_token,
            "token_type": "Bearer",
            "refresh_token": account.token.refresh_token,
            "expiry": expiry,
            "expires_in": 3599,
        },
        "auth_method": "consumer",
        "id_token_email": account.email,
    });
    if let Some(id_token) = &account.token.id_token {
        payload["id_token"] = serde_json::Value::String(id_token.clone());
    }
    if account.token.oauth_client_key.as_deref()
        == Some(crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY)
    {
        payload["unified"] = serde_json::Value::Bool(true);
    }
    serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())
}

pub(crate) fn serialize_unified_standalone_credentials(
    account: &crate::models::Account,
) -> Result<Vec<u8>, String> {
    let (selected_key, selected) = account
        .token
        .select_unified_channel()
        .ok_or_else(|| "Account does not hold a Unified (884) credential".to_string())?;
    let expiry_secs = if selected.expiry_timestamp > 10_000_000_000 {
        selected.expiry_timestamp / 1000
    } else {
        selected.expiry_timestamp
    };
    let expiry = chrono::DateTime::from_timestamp(expiry_secs, 0)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let mut payload = serde_json::json!({
        "token": {
            "access_token": selected.access_token,
            "token_type": "Bearer",
            "refresh_token": selected.refresh_token,
            "expiry": expiry,
            "expires_in": selected.expires_in,
        },
        "id_token_email": account.email,
        "unified": true,
    });
    if !selected.is_gcp_tos && selected_key != crate::modules::oauth::BUILTIN_GCP_CLIENT_KEY {
        payload["auth_method"] = serde_json::Value::String("consumer".to_string());
    }
    if let Some(id_token) = &selected.id_token {
        payload["id_token"] = serde_json::Value::String(id_token.clone());
    }
    serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())
}

fn write_unified_standalone_token_to_dir(
    gemini_dir: &std::path::Path,
    account: &crate::models::Account,
) -> Result<(), String> {
    if !gemini_dir.exists() {
        std::fs::create_dir_all(gemini_dir)
            .map_err(|e| format!("Failed to create .gemini directory: {}", e))?;
    }
    let payload = serialize_unified_standalone_credentials(account)?;
    let path = gemini_dir.join(crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE);
    crate::utils::fs::write_atomic_restricted(&path, &payload, 0o600)?;
    crate::modules::logger::log_info(&format!(
        "[Desktop] Successfully synced Unified fallback credentials to {:?} for: {}",
        path, account.email
    ));
    Ok(())
}

/// 辅助方法：向指定目录同步写入本地文件凭据
pub(crate) fn write_to_file_credentials_to_dir(
    gemini_dir: &std::path::Path,
    account: &crate::models::Account,
    target: FileCredentialTarget,
) -> Result<(), String> {
    if !gemini_dir.exists() {
        if let Err(e) = std::fs::create_dir_all(gemini_dir) {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Failed to create .gemini directory: {}",
                e
            ));
            return Err(format!("Failed to create .gemini directory: {}", e));
        }
    }

    let agy_payload = serialize_standalone_credentials(account)?;

    // 1. 同步写入 Standalone / IDE 语言服务原生降级凭据: ~/.gemini/jetski-standalone-oauth-token
    // 当系统 Keyring 不可用或超时时，agy 语言服务以此文件作为首要回退
    let standalone_token_path =
        gemini_dir.join(crate::modules::credential_contract::STANDALONE_TOKEN_FILE);
    if target != FileCredentialTarget::WslCompanions {
        if let Err(e) = std::fs::write(&standalone_token_path, &agy_payload) {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Failed to write jetski-standalone-oauth-token: {}",
                e
            ));
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &standalone_token_path,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
            crate::modules::logger::log_info(&format!(
                "[Desktop] Successfully synced fallback credentials to ~/.gemini/jetski-standalone-oauth-token for: {}",
                account.email
            ));
        }

        // 1.1 若账号持有 884 凭据，同时同步 Slot 1 文件回退 ~/.gemini/jetski-standalone-oauth-token-unified
        if account.token.select_unified_channel().is_some() {
            if let Err(e) = write_unified_standalone_token_to_dir(gemini_dir, account) {
                crate::modules::logger::log_warn(&format!(
                    "[Desktop] Failed to write jetski-standalone-oauth-token-unified: {}",
                    e
                ));
            }
        }
    }

    // Hub Desktop falls back to this file when the system keyring is unavailable
    // (#4149). Only an explicit classic desktop switch selects this fallback.
    // The shared keyring/WSL writer must not update a separate Hub profile.
    let hub_dir = gemini_dir.join("antigravity");
    if target == FileCredentialTarget::HubDesktop && hub_dir.is_dir() {
        if let Err(error) =
            crate::utils::fs::write_atomic(hub_dir.join("antigravity-oauth-token"), &agy_payload)
        {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Failed to sync Hub fallback credentials: {}",
                error
            ));
        }
    }

    // 2. 同步写入 Antigravity CLI (agy) 原生文件凭据: ~/.gemini/antigravity-cli/antigravity-oauth-token
    // 兼容 SSH 会话、tmux、Docker 容器以及无 D-Bus 桌面环境
    // [FIX #3728] 仅在切换 agy CLI 时同步写入该专属凭证，严禁经典款切号盲目覆盖破坏多端账号隔离
    if target == FileCredentialTarget::AgyCli {
        let agy_cli_dir = gemini_dir.join("antigravity-cli");
        if !agy_cli_dir.exists() {
            if let Err(e) = std::fs::create_dir_all(&agy_cli_dir) {
                crate::modules::logger::log_warn(&format!(
                    "[Desktop] Failed to create antigravity-cli directory: {}",
                    e
                ));
            }
        }

        let agy_token_path = agy_cli_dir.join("antigravity-oauth-token");
        {
            if let Err(e) = std::fs::write(&agy_token_path, &agy_payload) {
                crate::modules::logger::log_warn(&format!(
                    "[Desktop] Failed to write antigravity-oauth-token: {}",
                    e
                ));
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &agy_token_path,
                        std::fs::Permissions::from_mode(0o600),
                    );
                }
                crate::modules::logger::log_info(&format!(
                    "[Desktop] Successfully synced file-based credentials to ~/.gemini/antigravity-cli/antigravity-oauth-token for: {}",
                    account.email
                ));
            }
        }
    }

    // 2. 同步写入 Gemini CLI 凭据 (~/.gemini/oauth_creds.json 以及 ~/.gemini/google_accounts.json)
    let expiry_ms = if account.token.expiry_timestamp > 10_000_000_000 {
        account.token.expiry_timestamp
    } else {
        account.token.expiry_timestamp * 1000
    };

    #[derive(serde::Serialize)]
    struct OAuthCredsFile {
        access_token: String,
        refresh_token: String,
        token_type: String,
        expiry_date: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        id_token: Option<String>,
        scope: String,
    }

    let creds = OAuthCredsFile {
        access_token: account.token.access_token.clone(),
        refresh_token: account.token.refresh_token.clone(),
        token_type: "Bearer".to_string(),
        expiry_date: expiry_ms,
        id_token: account.token.id_token.clone(),
        scope: "https://www.googleapis.com/auth/userinfo.email openid https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.profile".to_string(),
    };

    let creds_path = gemini_dir.join("oauth_creds.json");
    let json_str = serde_json::to_string_pretty(&creds)
        .map_err(|e| format!("Failed to serialize oauth_creds JSON: {}", e))?;

    // WSL aliases can point to the standalone token; writing through them corrupts its schema.
    if target != FileCredentialTarget::WslCompanions || !creds_path.is_symlink() {
        if let Err(e) = std::fs::write(&creds_path, json_str) {
            return Err(format!("Failed to write oauth_creds.json: {}", e));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600));
        }
    }

    #[derive(serde::Serialize)]
    struct GoogleAccountsFile {
        active: String,
        old: Vec<String>,
    }

    let accounts_info = GoogleAccountsFile {
        active: account.email.clone(),
        old: vec![],
    };

    let accounts_path = gemini_dir.join("google_accounts.json");
    if target != FileCredentialTarget::WslCompanions || !accounts_path.is_symlink() {
        if let Ok(accounts_json_str) = serde_json::to_string_pretty(&accounts_info) {
            let _ = std::fs::write(&accounts_path, accounts_json_str);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &accounts_path,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
        }
    }

    crate::modules::logger::log_info(&format!(
        "[Desktop] Successfully synced file-based credentials to ~/.gemini/oauth_creds.json for: {}",
        account.email
    ));

    Ok(())
}

/// 热切号文件凭据落盘保障（Fixes #4026）
///
/// 在热切号路径终止 language_server 子进程之前调用，确认
/// `~/.gemini/jetski-standalone-oauth-token` 已被操作系统真实持久化并可读。
///
/// 策略：
///   1. 读取文件并验证其非空、包含新账号 email，确认写入已生效。
///   2. 若首次读取不符（极端情况：内核缓冲区未提交），重试一次写入，
///      最多等待 100ms，然后继续（文件写入失败不应阻断整个热切号流程，
///      Keyring 或 SQLite 仍可能提供有效凭据）。
///   3. 此函数对 macOS / Windows 无额外开销：写入总是同步完成，
///      读取验证在微秒级返回。
fn ensure_file_credentials_flushed(account: &crate::models::Account) {
    let gemini_dir = match dirs::home_dir() {
        Some(h) => h.join(".gemini"),
        None => return,
    };
    let use_unified_file = unified_marker_path().is_some_and(|p| p.is_file())
        && account.token.select_unified_channel().is_some();
    let token_filename = if use_unified_file {
        crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE
    } else {
        crate::modules::credential_contract::STANDALONE_TOKEN_FILE
    };
    let token_path = gemini_dir.join(token_filename);

    // 读取并验证文件是否包含新账号凭据
    let verified = std::fs::read_to_string(&token_path)
        .ok()
        .filter(|s| !s.is_empty() && s.contains(&account.email))
        .is_some();

    if !verified {
        // 文件尚不可见或内容仍为旧账号数据：重试写入一次
        crate::modules::logger::log_warn(
            "[Desktop] Hot switch: jetski-standalone-oauth-token not yet flushed; retrying write before kill.",
        );
        if let Err(e) = write_to_file_credentials(account, FileCredentialTarget::Shared) {
            crate::modules::logger::log_warn(&format!(
                "[Desktop] Hot switch: file credential retry write failed ({}); \
                 Keyring/SQLite paths will serve as fallback.",
                e
            ));
            return;
        }

        // 短暂等待让内核提交写入（最多 100ms），然后做最终验证
        std::thread::sleep(std::time::Duration::from_millis(100));
        let final_ok = std::fs::read_to_string(&token_path)
            .ok()
            .filter(|s| !s.is_empty() && s.contains(&account.email))
            .is_some();
        if final_ok {
            crate::modules::logger::log_info(
                "[Desktop] Hot switch: jetski-standalone-oauth-token confirmed flushed after retry.",
            );
        } else {
            crate::modules::logger::log_warn(
                "[Desktop] Hot switch: jetski-standalone-oauth-token still not confirmed after retry; \
                 proceeding — Keyring/SQLite paths remain active.",
            );
        }
    } else {
        crate::modules::logger::log_info(&format!(
            "[Desktop] Hot switch: jetski-standalone-oauth-token confirmed flushed for {}; \
             safe to terminate language_server.",
            account.email
        ));
    }
}

/// 辅助方法：同步写入本地文件凭据 (~/.gemini/antigravity-cli/antigravity-oauth-token 以及 ~/.gemini/oauth_creds.json)
/// 用于在 SSH 会话、容器环境或无系统 Keyring / D-Bus 的场景下保障 CLI/工具的凭据兼容性
fn write_to_file_credentials(
    account: &crate::models::Account,
    target: FileCredentialTarget,
) -> Result<(), String> {
    let home = match dirs::home_dir() {
        Some(h) => h,
        None => return Err("Failed to resolve user home directory".to_string()),
    };
    write_to_file_credentials_to_dir(&home.join(".gemini"), account, target)
}

/// 辅助方法：从指定目录的本地文件凭据读取 Token 作为跨平台回退
fn read_from_file_credentials_from_dir(
    gemini_dir: &std::path::Path,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    let marker_exists = gemini_dir
        .join(crate::modules::credential_contract::UNIFIED_SESSION_MARKER)
        .is_file();
    read_from_file_credentials_from_dir_for_slot(gemini_dir, marker_exists)
}

fn read_from_file_credentials_from_dir_for_slot(
    gemini_dir: &std::path::Path,
    marker_exists: bool,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    use crate::modules::credential_contract::{
        STANDALONE_TOKEN_FILE, UNIFIED_STANDALONE_TOKEN_FILE,
    };
    let unified_key = Some(crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY);
    let legacy_key = Some("antigravity");

    // 1. Strictly align file fallback order with native `slottedTokenStorage.active`:
    //    when `antigravity-unified-session` exists, prefer Slot 1 (`-unified`) over Slot 0.
    let cli_path = gemini_dir
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    let unified_path = gemini_dir.join(UNIFIED_STANDALONE_TOKEN_FILE);
    let legacy_path = gemini_dir.join(STANDALONE_TOKEN_FILE);
    let candidate_paths: Vec<(&std::path::Path, Option<&str>)> = if marker_exists {
        vec![
            (&unified_path, unified_key),
            (&cli_path, None),
            (&legacy_path, legacy_key),
        ]
    } else {
        vec![(&cli_path, None), (&legacy_path, legacy_key)]
    };
    for (path, default_key) in candidate_paths {
        if path.exists() {
            if let Ok(content) = fs::read_to_string(path) {
                if let Ok(state) = parse_keyring_payload_with_default_key(&content, default_key) {
                    return Ok(state);
                }
            }
        }
    }

    // 2. 回退到 oauth_creds.json
    let creds_path = gemini_dir.join("oauth_creds.json");
    if !creds_path.exists() {
        return Err(
            "No file-based credentials found (~/.gemini/antigravity-cli/antigravity-oauth-token or ~/.gemini/oauth_creds.json)"
                .to_string(),
        );
    }
    let content = fs::read_to_string(&creds_path)
        .map_err(|e| format!("Failed to read oauth_creds.json: {}", e))?;
    let json: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse oauth_creds.json: {}", e))?;
    let refresh_token = json
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Refresh token not found in oauth_creds.json".to_string())?
        .to_string();
    Ok(crate::modules::migration::ImportedOAuthState {
        refresh_token,
        is_gcp_tos: true,
        project_id: None,
        oauth_client_key: None,
    })
}

/// 辅助方法：从本地文件凭据读取 Token 作为跨平台回退
fn read_from_file_credentials() -> Result<crate::modules::migration::ImportedOAuthState, String> {
    let home =
        dirs::home_dir().ok_or_else(|| "Failed to resolve user home directory".to_string())?;
    read_from_file_credentials_from_dir(&home.join(".gemini"))
}

/// 读取 Antigravity CLI (agy) 原生与备份文件凭据，严格限制仅扫描 Antigravity
pub fn read_antigravity_cli_credentials() -> Vec<crate::modules::migration::ImportedOAuthState> {
    let mut states = Vec::new();
    let Some(home) = dirs::home_dir() else {
        return states;
    };

    let cli_dir = home.join(".gemini").join("antigravity-cli");
    let candidate_files = [
        (cli_dir.join("antigravity-oauth-token"), None),
        (
            cli_dir.join("antigravity-oauth-token.antigravity.bak"),
            None,
        ),
        (cli_dir.join("antigravity-oauth-token.bak"), None),
        (
            home.join(".gemini")
                .join(crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE),
            Some(crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY),
        ),
        (
            home.join(".gemini")
                .join(crate::modules::credential_contract::STANDALONE_TOKEN_FILE),
            Some("antigravity"),
        ),
    ];

    let mut seen_tokens = std::collections::HashSet::new();
    for (path, default_key) in &candidate_files {
        if path.exists() {
            if let Ok(content) = fs::read_to_string(path) {
                if let Ok(state) = parse_keyring_payload_with_default_key(&content, *default_key) {
                    if !state.refresh_token.is_empty()
                        && seen_tokens.insert(state.refresh_token.clone())
                    {
                        tracing::debug!(
                            "[CLI-Scan] Discovered Antigravity CLI OAuth state in {:?}",
                            path
                        );
                        states.push(state);
                    }
                }
            }
        }
    }

    states
}

/// 辅助方法：从宿主操作系统的 Keychain/Credentials Manager 读取 Token
pub fn read_from_system_keyring() -> Result<crate::modules::migration::ImportedOAuthState, String> {
    read_system_credentials(true, false)
}

/// Read only the system store: stale fallback files must not confirm an agy switch.
/// Bypasses the passive read cache so post-switch verification and explicit imports are fresh.
pub(crate) fn read_from_system_keyring_only(
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    read_system_credentials(false, true)
}

/// Passive status detection reader for system credentials:
/// uses single-flight coordination, short TTL cache, and denial cooldown on macOS,
/// falling back cleanly to passwordless local credential files when Keychain is denied or absent.
pub(crate) fn read_from_system_keyring_passive(
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    read_system_credentials(true, false)
}

fn verify_agy_credentials(expected: &str, stored: &str) -> Result<(), String> {
    if expected.is_empty() || expected != stored {
        return Err(
            "Stored agy credentials do not match the selected account; the switch was not confirmed."
                .to_string(),
        );
    }
    Ok(())
}

fn active_keyring_slot(marker_exists: bool) -> (&'static str, &'static str) {
    use crate::modules::credential_contract::{LEGACY_KEYRING_ACCOUNT, UNIFIED_KEYRING_ACCOUNT};
    if marker_exists {
        (
            UNIFIED_KEYRING_ACCOUNT,
            crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY,
        )
    } else {
        (LEGACY_KEYRING_ACCOUNT, "antigravity")
    }
}

fn read_system_credentials(
    allow_file_fallback: bool,
    bypass_cache: bool,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    use crate::modules::credential_contract::KEYRING_SERVICE;

    #[cfg(target_os = "windows")]
    let _ = bypass_cache;

    // Mirror native `slottedTokenStorage.active`: select Slot 1 iff `antigravity-unified-session`
    // exists, otherwise Slot 0 so a leftover Slot 1 entry never shadows an active legacy login.
    let marker_exists = unified_marker_path().is_some_and(|p| p.is_file());
    let (target_account, default_client_key) = active_keyring_slot(marker_exists);

    #[cfg(target_os = "macos")]
    {
        let secret_str = match read_macos_keychain_generic_password(
            KEYRING_SERVICE,
            target_account,
            bypass_cache,
        ) {
            KeychainLookupOutcome::Found(secret) => secret,
            KeychainLookupOutcome::NotFound | KeychainLookupOutcome::Denied(_) => {
                if allow_file_fallback {
                    if let Ok(file_state) = read_from_file_credentials() {
                        return Ok(file_state);
                    }
                }
                return Err(format!(
                    "No credential found in macOS Keychain for {KEYRING_SERVICE}:{target_account}"
                ));
            }
        };

        let (payload_str, _) =
            crate::modules::credential_contract::decode_keyring_payload(&secret_str)?;

        return parse_keyring_payload_with_default_key(&payload_str, Some(default_client_key));
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;

        #[repr(C)]
        struct FILETIME {
            dw_low_date_time: u32,
            dw_high_date_time: u32,
        }

        #[repr(C)]
        struct CREDENTIALW {
            flags: u32,
            cred_type: u32,
            target_name: *const u16,
            comment: *const u16,
            last_written: FILETIME,
            credential_blob_size: u32,
            credential_blob: *mut u8,
            persist: u32,
            attribute_count: u32,
            attributes: *const std::ffi::c_void,
            target_alias: *const u16,
            user_name: *const u16,
        }

        #[link(name = "advapi32")]
        extern "system" {
            fn CredReadW(
                target_name: *const u16,
                type_: u32,
                flags: u32,
                credential: *mut *mut CREDENTIALW,
            ) -> i32;
            fn CredFree(buffer: *mut std::ffi::c_void);
        }

        let target = format!("{KEYRING_SERVICE}:{target_account}");
        let target_wide: Vec<u16> = std::ffi::OsStr::new(&target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        unsafe {
            let res = CredReadW(target_wide.as_ptr(), 1, 0, &mut cred_ptr);
            if res == 0 || cred_ptr.is_null() {
                if allow_file_fallback {
                    if let Ok(file_state) = read_from_file_credentials() {
                        return Ok(file_state);
                    }
                }
                return Err(format!(
                    "No credential found in Windows Credential Manager for {target}"
                ));
            }

            let cred = &*cred_ptr;
            let blob = std::slice::from_raw_parts(
                cred.credential_blob,
                cred.credential_blob_size as usize,
            );
            let payload_str = String::from_utf8_lossy(blob).to_string();
            CredFree(cred_ptr as *mut std::ffi::c_void);
            let (decoded, _) =
                crate::modules::credential_contract::decode_keyring_payload(&payload_str)?;

            return parse_keyring_payload_with_default_key(&decoded, Some(default_client_key));
        }
    }

    #[cfg(target_os = "linux")]
    {
        let attrs = ["service", KEYRING_SERVICE, "username", target_account];
        let outcome = system_keychain_coordinator().read_with(
            KEYRING_SERVICE,
            target_account,
            bypass_cache,
            || {
                let args =
                    crate::modules::credential_contract::linux_secret_tool_lookup_args(&attrs);
                match Command::new("secret-tool").args(&args).output() {
                    Ok(out) if out.status.success() => KeychainLookupOutcome::Found(
                        String::from_utf8_lossy(&out.stdout).trim().to_string(),
                    ),
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        classify_linux_secret_tool_failure(out.status.code(), &stderr)
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        KeychainLookupOutcome::Denied(
                            "Linux Secret Service utility 'secret-tool' not found (未检测到 secret-tool 工具).\n\
                             Please install libsecret-tools to enable Keyring storage:\n\
                             • Ubuntu / Debian: sudo apt install -y libsecret-tools\n\
                             • Fedora / RHEL: sudo dnf install -y libsecret\n\
                             • Arch Linux: sudo pacman -S libsecret"
                                .to_string(),
                        )
                    }
                    Err(e) => KeychainLookupOutcome::Denied(format!(
                        "Failed to execute secret-tool: {}",
                        e
                    )),
                }
            },
        );

        match outcome {
            KeychainLookupOutcome::Found(payload_str) => {
                let (decoded, _) =
                    crate::modules::credential_contract::decode_keyring_payload(&payload_str)?;
                return parse_keyring_payload_with_default_key(&decoded, Some(default_client_key));
            }
            KeychainLookupOutcome::NotFound => {
                if allow_file_fallback {
                    if let Ok(file_state) = read_from_file_credentials() {
                        return Ok(file_state);
                    }
                }
                return Err(format!(
                    "No credential found in Linux secret-tool for {KEYRING_SERVICE}:{target_account}"
                ));
            }
            KeychainLookupOutcome::Denied(reason) => {
                if allow_file_fallback {
                    if let Ok(file_state) = read_from_file_credentials() {
                        return Ok(file_state);
                    }
                }
                return Err(reason);
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err("Keyring not supported on this operating system".to_string())
    }
}

fn parse_keyring_payload(
    payload_str: &str,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    parse_keyring_payload_with_default_key(payload_str, None)
}

fn parse_keyring_payload_with_default_key(
    payload_str: &str,
    default_client_key: Option<&str>,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    let json: serde_json::Value = serde_json::from_str(payload_str)
        .map_err(|e| format!("Failed to parse keyring payload JSON: {}", e))?;

    let refresh_token = json
        .get("token")
        .and_then(|t| t.get("refresh_token"))
        .and_then(|v| v.as_str())
        .or_else(|| json.get("refresh_token").and_then(|v| v.as_str()))
        .ok_or_else(|| "Refresh Token not found in keyring payload".to_string())?
        .to_string();

    let project_id = json
        .get("project_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let oauth_client_key = if json.get("unified").and_then(|v| v.as_bool()) == Some(true) {
        Some(crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.to_string())
    } else {
        default_client_key.map(str::to_string)
    };

    Ok(crate::modules::migration::ImportedOAuthState {
        refresh_token,
        is_gcp_tos: true,
        project_id,
        oauth_client_key,
    })
}

/// Resolve the Antigravity ACP IDE Plugin directory (`$GEMINI_HOME/antigravity-acp` or `~/.gemini/antigravity-acp`).
fn resolve_acp_dir() -> Result<std::path::PathBuf, String> {
    if let Ok(gemini_home) = std::env::var("GEMINI_HOME") {
        let trimmed = gemini_home.trim();
        if !trimmed.is_empty() {
            let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
                dirs::home_dir()
                    .ok_or_else(|| "Failed to resolve user home directory".to_string())?
                    .join(rest)
            } else if trimmed == "~" {
                dirs::home_dir()
                    .ok_or_else(|| "Failed to resolve user home directory".to_string())?
            } else {
                std::path::PathBuf::from(trimmed)
            };
            return Ok(expanded.join("antigravity-acp"));
        }
    }

    let home =
        dirs::home_dir().ok_or_else(|| "Failed to resolve user home directory".to_string())?;
    Ok(home.join(".gemini").join("antigravity-acp"))
}

/// Write Antigravity ACP IDE Plugin (`antigravity-acp`) credentials (`acp_token.json`, `settings.json`, and macOS Keychain).
pub fn write_to_acp_credentials(account: &crate::models::Account) -> Result<(), String> {
    let acp_dir = resolve_acp_dir()?;
    if !acp_dir.exists() {
        std::fs::create_dir_all(&acp_dir)
            .map_err(|e| format!("Failed to create antigravity-acp directory: {}", e))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&acp_dir, std::fs::Permissions::from_mode(0o700));
    }

    let token_path = acp_dir.join("acp_token.json");

    // Preserve existing project_id if the account does not carry one and the existing file belongs to the same refresh token
    let existing_project_id = if token_path.exists() {
        std::fs::read_to_string(&token_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| {
                let same_rt = v
                    .get("refresh_token")
                    .and_then(|r| r.as_str())
                    .map(|r| r == account.token.refresh_token)
                    .unwrap_or(false);
                if same_rt {
                    v.get("project_id")
                        .and_then(|p| p.as_str())
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty())
                } else {
                    None
                }
            })
    } else {
        None
    };

    let project_id = account
        .token
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(existing_project_id)
        .unwrap_or_default();

    #[derive(serde::Serialize)]
    struct AcpCredentialInfo {
        client_id: String,
        client_secret: String,
        refresh_token: String,
        token_uri: String,
        scopes: Vec<String>,
        project_id: String,
    }

    let acp_cred = AcpCredentialInfo {
        client_id: "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com"
            .to_string(),
        client_secret: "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".to_string(),
        refresh_token: account.token.refresh_token.clone(),
        token_uri: "https://oauth2.googleapis.com/token".to_string(),
        scopes: vec![
            "https://www.googleapis.com/auth/cloud-platform".to_string(),
            "https://www.googleapis.com/auth/userinfo.email".to_string(),
            "https://www.googleapis.com/auth/aicode".to_string(),
        ],
        project_id,
    };

    let acp_json = serde_json::to_string(&acp_cred)
        .map_err(|e| format!("Failed to serialize acp_token.json: {}", e))?;

    crate::utils::fs::write_atomic(&token_path, acp_json.as_bytes())
        .map_err(|e| format!("Failed to write acp_token.json: {}", e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600));
    }

    // Ensure settings.json has auth.type = "oauth-personal" while preserving existing keys (e.g. gcp)
    let settings_path = acp_dir.join("settings.json");
    let mut settings_obj = if settings_path.exists() {
        std::fs::read_to_string(&settings_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    if let Some(map) = settings_obj.as_object_mut() {
        let auth_entry = map
            .entry("auth".to_string())
            .or_insert_with(|| serde_json::json!({}));
        if !auth_entry.is_object() {
            *auth_entry = serde_json::json!({});
        }
        if let Some(auth_map) = auth_entry.as_object_mut() {
            auth_map.insert(
                "type".to_string(),
                serde_json::Value::String("oauth-personal".to_string()),
            );
        }
    }

    if let Ok(mut settings_str) = serde_json::to_string_pretty(&settings_obj) {
        settings_str.push('\n');
        let _ = crate::utils::fs::write_atomic(&settings_path, settings_str.as_bytes());
    }

    // On macOS, agy_acp_server uses the OS Keychain (service="gemini", account="antigravity-acp")
    // storing the raw JSON string (via ctypes Security framework).
    // In tests with temporary GEMINI_HOME, do not touch the user's real host Keychain.
    #[cfg(target_os = "macos")]
    {
        if std::env::var("GEMINI_HOME").is_err() {
            if let Err(err_msg) =
                write_macos_keychain_generic_password("gemini", "antigravity-acp", &acp_json)
            {
                crate::modules::logger::log_warn(&format!(
                    "[ACP] macOS Keychain update for antigravity-acp returned non-zero ({}); file store at {:?} is updated.",
                    err_msg,
                    token_path
                ));
            }
        }
    }

    crate::modules::logger::log_info(&format!(
        "[ACP] Successfully synced IDE Plugin credentials to {:?} for: {}",
        token_path, account.email
    ));

    Ok(())
}

/// Read the active Antigravity ACP IDE Plugin (`antigravity-acp`) OAuth state (authoritative).
pub fn read_acp_credentials() -> Result<crate::modules::migration::ImportedOAuthState, String> {
    read_acp_credentials_inner(true)
}

/// Passive status detection reader for `antigravity-acp`:
/// skips macOS Keychain probing when the `~/.gemini/antigravity-acp` directory does not exist,
/// prefers the passwordless `acp_token.json` file when present, and otherwise uses single-flight
/// cached Keychain lookup with denial cooldown.
pub(crate) fn read_acp_credentials_passive(
    has_known_acp_account: bool,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    let acp_dir = resolve_acp_dir()?;
    let token_path = acp_dir.join("acp_token.json");
    if token_path.exists() {
        if let Ok(content) = fs::read_to_string(&token_path) {
            if let Ok(state) = parse_keyring_payload(&content) {
                if !state.refresh_token.is_empty() {
                    return Ok(state);
                }
            }
        }
    }

    if !acp_dir.exists() && !has_known_acp_account {
        return Err(format!(
            "Antigravity ACP directory does not exist at {:?}",
            acp_dir
        ));
    }

    read_acp_credentials_inner(false)
}

fn read_acp_credentials_inner(
    bypass_cache: bool,
) -> Result<crate::modules::migration::ImportedOAuthState, String> {
    // 1. Prefer local file store if present (fast, zero permission popups, isolated)
    let acp_dir = resolve_acp_dir()?;
    let token_path = acp_dir.join("acp_token.json");
    if token_path.exists() {
        if let Ok(content) = fs::read_to_string(&token_path) {
            if let Ok(state) = parse_keyring_payload(&content) {
                if !state.refresh_token.is_empty() {
                    return Ok(state);
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    let _ = bypass_cache;

    // 2. Fall back to macOS Keychain if file store is absent/empty and not in test environment
    #[cfg(target_os = "macos")]
    {
        if std::env::var("GEMINI_HOME").is_err() {
            if let KeychainLookupOutcome::Found(secret_str) =
                read_macos_keychain_generic_password("gemini", "antigravity-acp", bypass_cache)
            {
                if let Ok(state) = parse_keyring_payload(&secret_str) {
                    if !state.refresh_token.is_empty() {
                        return Ok(state);
                    }
                }
            }
        }
    }

    if !token_path.exists() {
        return Err(format!(
            "No Antigravity ACP credential file found at {:?}",
            token_path
        ));
    }

    let content = fs::read_to_string(&token_path)
        .map_err(|e| format!("Failed to read acp_token.json: {}", e))?;
    parse_keyring_payload(&content)
}

/// Scan all Antigravity ACP IDE Plugin credential files (`acp_token.json` and backups).
pub fn read_antigravity_acp_credentials() -> Vec<crate::modules::migration::ImportedOAuthState> {
    let mut states = Vec::new();
    let mut seen_tokens = std::collections::HashSet::new();

    if let Ok(primary) = read_acp_credentials() {
        if !primary.refresh_token.is_empty() && seen_tokens.insert(primary.refresh_token.clone()) {
            states.push(primary);
        }
    }

    if let Ok(acp_dir) = resolve_acp_dir() {
        let candidate_files = [
            acp_dir.join("acp_token.json"),
            acp_dir.join("acp_token.json.bak"),
        ];
        for path in &candidate_files {
            if path.exists() {
                if let Ok(content) = fs::read_to_string(path) {
                    if let Ok(state) = parse_keyring_payload(&content) {
                        if !state.refresh_token.is_empty()
                            && seen_tokens.insert(state.refresh_token.clone())
                        {
                            tracing::debug!(
                                "[ACP-Scan] Discovered Antigravity ACP OAuth state in {:?}",
                                path
                            );
                            states.push(state);
                        }
                    }
                }
            }
        }
    }

    states
}

/// Switch the Antigravity ACP IDE Plugin account, verify persisted credentials, and restart running `agy_acp_server` processes.
pub fn switch_acp_account(account: &crate::models::Account) -> Result<usize, String> {
    // 1. Write credentials before killing any running agy_acp_server process
    write_to_acp_credentials(account)?;

    // 2. Terminate running agy_acp_server processes so the host IDE respawns them with new credentials
    let killed = process::kill_acp_server_processes();
    if killed > 0 {
        // Re-assert credentials after terminating processes to prevent any in-flight refresh race from overwriting acp_token.json
        let _ = write_to_acp_credentials(account);
    }

    // 3. Verify stored credentials match
    let stored = read_acp_credentials()?;
    if account.token.refresh_token.is_empty() || stored.refresh_token != account.token.refresh_token
    {
        return Err(
            "Stored ACP IDE Plugin credentials do not match the selected account; the switch was not confirmed."
                .to_string(),
        );
    }

    Ok(killed)
}

/// Headless/Docker 实现：仅执行数据层操作，忽略 UI 和进程控制
pub struct HeadlessIntegration;

impl SystemIntegration for HeadlessIntegration {
    async fn on_account_switch(
        &self,
        account: &crate::models::Account,
        _target_ide: Option<&str>,
    ) -> Result<(), String> {
        if _target_ide == Some("agy") {
            return Err(
                "Switching to the agy CLI is not supported in headless mode (no host keyring access)."
                    .to_string(),
            );
        }

        if is_acp_target(_target_ide) {
            write_to_acp_credentials(account)?;
            crate::modules::logger::log_info(&format!(
                "[Headless] ACP IDE Plugin credentials updated for: {}",
                account.email
            ));
            return Ok(());
        }

        crate::modules::logger::log_info(&format!(
            "[Headless] Account switched in memory: {}",
            account.email
        ));
        // Docker 模式下通常不直接控制宿主机的 VS Code 进程
        // 如果需要同步配置 to 某个 volume，可以在此处添加逻辑
        Ok(())
    }

    fn update_tray(&self) {
        // No-op
    }

    fn show_notification(&self, title: &str, body: &str) {
        crate::modules::logger::log_info(&format!("[Log Notification] {}: {}", title, body));
    }
}

/// CLI 模式实现：支持向宿主操作系统的 Keychain/Keyring 写入凭据（用于终端命令行切号）
pub struct CliIntegration;

impl SystemIntegration for CliIntegration {
    async fn on_account_switch(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
    ) -> Result<(), String> {
        if target_ide == Some("agy") {
            let unified_action = resolve_unified_slot_action_for_host(account, None, false, true);
            #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
            if unified_action == UnifiedSlotAction::SaveUnified {
                sync_unified_app_keyring(account, None, false, true)?;
            }
            write_to_system_keyring(account)?;
            let _ = write_to_file_credentials(account, FileCredentialTarget::AgyCli);
            if unified_action == UnifiedSlotAction::RemoveUnified {
                remove_unified_session();
            }
            clear_credential_user_scope();
            let stored = read_from_system_keyring_only()?;
            let expected_rt = expected_refresh_token_for_active_slot(account);
            verify_agy_credentials(&expected_rt, &stored.refresh_token)?;

            if let Ok(storage_path) = device::get_storage_path(target_ide) {
                if let Some(ref profile) = account.device_profile {
                    let _ = device::write_profile(&storage_path, profile);
                }
            }
            return Ok(());
        }

        if is_acp_target(target_ide) {
            let _ = switch_acp_account(account)?;
            return Ok(());
        }

        let classic_running = process::is_antigravity_running(None);
        let ide_running = process::is_antigravity_running(Some("ide"));
        let classic_exe = process::get_antigravity_executable_path(Some("classic"));
        let ide_exe = process::get_antigravity_executable_path(Some("ide"));
        let ide_exe_str = ide_exe.as_ref().map(|p| p.to_string_lossy().to_string());

        let (is_ide, effective_target) = resolve_effective_target(
            target_ide,
            classic_running,
            ide_running,
            classic_exe.is_some(),
            ide_exe_str.as_deref(),
        );

        if let Ok(storage_path) = device::get_storage_path(effective_target) {
            if let Some(ref profile) = account.device_profile {
                let _ = device::write_profile(&storage_path, profile);
            }
        }
        device::sync_classic_app_storage_onboarding(
            effective_target,
            &account.email,
            account.token.is_gcp_tos,
        );

        let unified_action = resolve_unified_slot_action_for_host(account, None, is_ide, false);
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if unified_action == UnifiedSlotAction::SaveUnified {
            sync_unified_app_keyring(account, None, is_ide, false)?;
        }
        let _ = write_to_system_keyring(account);
        if let Ok(db_path) = db::get_db_path(effective_target) {
            if db_path.exists()
                && db::inject_token(
                    &db_path,
                    &account.token.access_token,
                    &account.token.refresh_token,
                    account.token.expiry_timestamp,
                    &account.email,
                    account.token.is_gcp_tos,
                    account.token.project_id.as_deref(),
                    account.token.id_token.as_deref(),
                    account.token.oauth_client_key.as_deref(),
                    effective_target,
                )
                .is_ok()
            {
                if let Some(ref profile) = account.device_profile {
                    let _ = db::write_service_machine_id(&db_path, &profile.dev_device_id);
                }
            }
        }
        let credential_target = if is_ide {
            FileCredentialTarget::Shared
        } else {
            FileCredentialTarget::HubDesktop
        };
        let _ = write_to_file_credentials(account, credential_target);
        if unified_action == UnifiedSlotAction::RemoveUnified {
            remove_unified_session();
        }
        clear_credential_user_scope();
        Ok(())
    }

    fn update_tray(&self) {}
    fn show_notification(&self, title: &str, body: &str) {
        crate::modules::logger::log_info(&format!("[CLI Notification] {}: {}", title, body));
    }
}

/// 系统集成管理器：替代 Arc<dyn SystemIntegration> 以解决 async trait 的 dyn 兼容性问题
#[derive(Clone)]
pub enum SystemManager {
    Desktop(tauri::AppHandle),
    Headless,
    Cli,
}

impl SystemManager {
    pub async fn on_account_switch(
        &self,
        account: &Account,
        target_ide: Option<&str>,
    ) -> Result<(), String> {
        self.on_account_switch_with_wsl_scope(account, target_ide, None)
            .await
    }

    pub async fn on_account_switch_with_wsl_scope(
        &self,
        account: &Account,
        target_ide: Option<&str>,
        verified_wsl_scope: Option<crate::modules::wsl_sync::VerifiedWslSyncScope>,
    ) -> Result<(), String> {
        match self {
            SystemManager::Desktop(handle) => {
                let integration = DesktopIntegration {
                    app_handle: handle.clone(),
                };
                integration
                    .on_account_switch_with_wsl_scope(account, target_ide, verified_wsl_scope)
                    .await
            }
            SystemManager::Headless => {
                let integration = HeadlessIntegration;
                integration
                    .on_account_switch_with_wsl_scope(account, target_ide, verified_wsl_scope)
                    .await
            }
            SystemManager::Cli => {
                let integration = CliIntegration;
                integration
                    .on_account_switch_with_wsl_scope(account, target_ide, verified_wsl_scope)
                    .await
            }
        }
    }

    pub fn update_tray(&self) {
        if let SystemManager::Desktop(handle) = self {
            let integration = DesktopIntegration {
                app_handle: handle.clone(),
            };
            integration.update_tray();
        }
    }

    pub fn show_notification(&self, title: &str, body: &str) {
        match self {
            SystemManager::Desktop(handle) => {
                let integration = DesktopIntegration {
                    app_handle: handle.clone(),
                };
                integration.show_notification(title, body);
            }
            SystemManager::Headless => {
                let integration = HeadlessIntegration;
                integration.show_notification(title, body);
            }
            SystemManager::Cli => {
                let integration = CliIntegration;
                integration.show_notification(title, body);
            }
        }
    }

    pub fn handles_wsl_sync(&self, target_ide: Option<&str>) -> bool {
        match self {
            SystemManager::Desktop(_) => desktop_handles_wsl_sync(target_ide),
            SystemManager::Headless | SystemManager::Cli => false,
        }
    }
}

impl SystemIntegration for SystemManager {
    async fn on_account_switch(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
    ) -> Result<(), String> {
        self.on_account_switch(account, target_ide).await
    }

    async fn on_account_switch_with_wsl_scope(
        &self,
        account: &crate::models::Account,
        target_ide: Option<&str>,
        verified_wsl_scope: Option<crate::modules::wsl_sync::VerifiedWslSyncScope>,
    ) -> Result<(), String> {
        self.on_account_switch_with_wsl_scope(account, target_ide, verified_wsl_scope)
            .await
    }

    fn update_tray(&self) {
        self.update_tray();
    }

    fn show_notification(&self, title: &str, body: &str) {
        self.show_notification(title, body);
    }

    fn handles_wsl_sync(&self, target_ide: Option<&str>) -> bool {
        self.handles_wsl_sync(target_ide)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_classic_session_requires_full_restart_for_supported_hosts() {
        assert!(requires_unified_classic_full_restart(
            Some("classic"),
            false,
            Some("2.40.0"),
            false,
            true,
        ));
        assert!(requires_unified_classic_full_restart(
            Some("classic"),
            false,
            Some("2.41.0"),
            true,
            false,
        ));
        assert!(!requires_unified_classic_full_restart(
            Some("classic"),
            false,
            Some("2.39.0"),
            false,
            true,
        ));
        assert!(!requires_unified_classic_full_restart(
            Some("ide"),
            true,
            Some("2.40.0"),
            true,
            true,
        ));
        assert!(!requires_unified_classic_full_restart(
            Some("agy"),
            false,
            Some("2.40.0"),
            true,
            true,
        ));
        assert!(requires_unified_classic_full_restart(
            Some("classic"),
            false,
            None,
            true,
            false,
        ));
    }

    #[test]
    fn agy_credentials_require_an_exact_nonempty_readback() {
        assert!(verify_agy_credentials("selected-token", "selected-token").is_ok());
        assert!(verify_agy_credentials("", "").is_err());
        let error = verify_agy_credentials("selected-token", "other-token").unwrap_err();
        assert!(!error.contains("selected-token"));
        assert!(!error.contains("other-token"));
    }

    #[test]
    fn test_parse_keyring_payload_nested_token() {
        let payload = r#"{
            "token": {
                "access_token": "ya29.test",
                "token_type": "Bearer",
                "refresh_token": "1//test_refresh_token_123",
                "expiry": "2026-09-19T10:00:00.000000Z"
            },
            "auth_method": "consumer"
        }"#;
        let state = parse_keyring_payload(payload).expect("Failed to parse nested keyring payload");
        assert_eq!(state.refresh_token, "1//test_refresh_token_123");
        assert!(state.is_gcp_tos);
    }

    #[test]
    fn test_parse_keyring_payload_flat_token() {
        let payload = r#"{
            "access_token": "ya29.test",
            "refresh_token": "1//test_refresh_token_flat"
        }"#;
        let state = parse_keyring_payload(payload).expect("Failed to parse flat keyring payload");
        assert_eq!(state.refresh_token, "1//test_refresh_token_flat");
    }

    #[test]
    fn test_parse_keyring_payload_missing_token() {
        let payload = r#"{ "auth_method": "consumer" }"#;
        let res = parse_keyring_payload(payload);
        assert!(res.is_err());
    }

    #[test]
    fn test_resolve_effective_target_explicit_classic() {
        // 显式指定 classic，即便 IDE 正在运行或只有 IDE exe，也必须严格判定为经典版
        let (is_ide, effective) = resolve_effective_target(
            Some("classic"),
            false,
            true,
            false,
            Some("/Applications/Antigravity IDE.app"),
        );
        assert!(!is_ide);
        assert_eq!(effective, Some("classic"));
    }

    #[test]
    fn test_resolve_effective_target_explicit_ide() {
        // 显式指定 ide，必须判定为 ide
        let (is_ide, effective) = resolve_effective_target(Some("ide"), true, false, true, None);
        assert!(is_ide);
        assert_eq!(effective, Some("ide"));
    }

    #[test]
    fn test_resolve_effective_target_autodetect_classic_running() {
        // target_ide 为 None，经典版正在运行，必须优先保持经典版
        let (is_ide, effective) = resolve_effective_target(
            None,
            true,
            true,
            true,
            Some("/Applications/Antigravity IDE.app"),
        );
        assert!(!is_ide);
        assert_eq!(effective, None);
    }

    #[test]
    fn test_resolve_effective_target_autodetect_ide_running_only() {
        // target_ide 为 None，仅 IDE 正在运行，推导为 IDE
        let (is_ide, effective) = resolve_effective_target(
            None,
            false,
            true,
            true,
            Some("/Applications/Antigravity IDE.app"),
        );
        assert!(is_ide);
        assert_eq!(effective, Some("ide"));
    }

    #[test]
    fn test_resolve_effective_target_autodetect_classic_exe_exists() {
        // target_ide 为 None，两者均未运行，但经典版 exe 存在，优先经典版
        let (is_ide, effective) = resolve_effective_target(
            None,
            false,
            false,
            true,
            Some("/Applications/Antigravity IDE.app"),
        );
        assert!(!is_ide);
        assert_eq!(effective, None);
    }

    #[test]
    fn test_resolve_effective_target_autodetect_fallback_ide_exe() {
        // target_ide 为 None，两者均未运行，无经典版但有 IDE exe，推导为 IDE
        let (is_ide, effective) = resolve_effective_target(
            None,
            false,
            false,
            false,
            Some("/Applications/Antigravity IDE.app"),
        );
        assert!(is_ide);
        assert_eq!(effective, Some("ide"));

        // 测试下划线命名 antigravity_ide
        let (is_ide_underscore, effective_underscore) = resolve_effective_target(
            None,
            false,
            false,
            false,
            Some("/usr/local/bin/antigravity_ide"),
        );
        assert!(is_ide_underscore);
        assert_eq!(effective_underscore, Some("ide"));
    }

    #[test]
    fn test_resolve_effective_target_autodetect_default_fallback() {
        // target_ide 为 None，均未运行且均未检测到 exe，默认保底经典版
        let (is_ide, effective) = resolve_effective_target(None, false, false, false, None);
        assert!(!is_ide);
        assert_eq!(effective, None);
    }

    #[test]
    fn test_resolve_effective_target_detects_windows_ide_260_install_path() {
        // [FIX #3762] Windows 2.6.0 IDE 安装在 AppData\Local\Programs\Antigravity IDE，
        // 可执行文件名仍为 Antigravity.exe，必须靠安装目录的 IDE 命名推导为 IDE 目标。
        let (is_ide, effective) = resolve_effective_target(
            None,
            false,
            false,
            false,
            Some(r"C:\Users\user\AppData\Local\Programs\Antigravity IDE\Antigravity.exe"),
        );
        assert!(is_ide);
        assert_eq!(effective, Some("ide"));

        // 经典版同路径不得被推导为 IDE
        let (is_ide_classic, effective_classic) = resolve_effective_target(
            None,
            false,
            false,
            false,
            Some(r"C:\Users\user\AppData\Local\Programs\Antigravity\Antigravity.exe"),
        );
        assert!(!is_ide_classic);
        assert_eq!(effective_classic, None);
    }

    #[test]
    fn test_classic_credential_file_sync_writes_jetski_and_oauth_creds() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let gemini_dir = temp_dir.path().join(".gemini");
        let hub_dir = gemini_dir.join("antigravity");
        let hub_token_path = hub_dir.join("antigravity-oauth-token");

        let token = crate::models::TokenData::new(
            "ya29.classic_access_token".to_string(),
            "1//classic_refresh_token".to_string(),
            3600,
            Some("classic-user@example.com".to_string()),
            Some("proj-classic".to_string()),
            None,
            true,
            Some("id-token-classic".to_string()),
        );
        let account = crate::models::Account::new(
            "classic-acc-1".to_string(),
            "classic-user@example.com".to_string(),
            token,
        );

        // 模拟经典款切号写入凭据
        let res = write_to_file_credentials_to_dir(
            &gemini_dir,
            &account,
            FileCredentialTarget::HubDesktop,
        );
        assert!(res.is_ok());

        assert!(!hub_dir.exists(), "A switch must not create a Hub profile");

        std::fs::create_dir(&hub_dir).unwrap();
        std::fs::write(&hub_token_path, "{}").unwrap();
        write_to_file_credentials_to_dir(&gemini_dir, &account, FileCredentialTarget::HubDesktop)
            .unwrap();

        let hub_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&hub_token_path).unwrap()).unwrap();
        assert_eq!(
            hub_json["token"]["refresh_token"],
            "1//classic_refresh_token"
        );
        assert_eq!(hub_json["id_token_email"], "classic-user@example.com");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&hub_token_path)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // 1. 验证 jetski-standalone-oauth-token 写入成功且内容正确 (Fixes #3829)
        let standalone_path = gemini_dir.join("jetski-standalone-oauth-token");
        assert!(standalone_path.exists());
        let standalone_content = std::fs::read_to_string(&standalone_path).unwrap();
        let standalone_json: serde_json::Value = serde_json::from_str(&standalone_content).unwrap();
        assert_eq!(
            standalone_json["token"]["access_token"],
            "ya29.classic_access_token"
        );
        assert_eq!(
            standalone_json["token"]["refresh_token"],
            "1//classic_refresh_token"
        );
        assert_eq!(standalone_json["token"]["token_type"], "Bearer");
        assert_eq!(standalone_json["auth_method"], "consumer");
        assert_eq!(
            standalone_json["id_token_email"],
            "classic-user@example.com"
        );
        assert_eq!(standalone_json["id_token"], "id-token-classic");

        // 2. 验证 read_from_file_credentials_from_dir 能够以此文件作为原生回退读取
        let readback = read_from_file_credentials_from_dir(&gemini_dir).unwrap();
        assert_eq!(readback.refresh_token, "1//classic_refresh_token");

        // 3. 验证 oauth_creds.json 与 google_accounts.json 正确生成
        let oauth_path = gemini_dir.join("oauth_creds.json");
        assert!(oauth_path.exists());
        let oauth_content = std::fs::read_to_string(&oauth_path).unwrap();
        let oauth_json: serde_json::Value = serde_json::from_str(&oauth_content).unwrap();
        assert_eq!(oauth_json["refresh_token"], "1//classic_refresh_token");

        let accounts_path = gemini_dir.join("google_accounts.json");
        assert!(accounts_path.exists());
        let accounts_content = std::fs::read_to_string(&accounts_path).unwrap();
        let accounts_json: serde_json::Value = serde_json::from_str(&accounts_content).unwrap();
        assert_eq!(accounts_json["active"], "classic-user@example.com");

        // 4. 验证严格隔离：经典款切号不得写入 antigravity-cli 凭据
        let agy_cli_token_path = gemini_dir
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        assert!(
            !agy_cli_token_path.exists(),
            "Classic switch must NOT write antigravity-cli credentials"
        );
    }

    #[test]
    fn test_agy_cli_credential_sync_writes_dedicated_cli_token() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let gemini_dir = temp_dir.path().join(".gemini");

        let token = crate::models::TokenData::new(
            "ya29.agy_access_token".to_string(),
            "1//agy_refresh_token".to_string(),
            3600,
            Some("agy-user@example.com".to_string()),
            None,
            None,
            true,
            None,
        );
        let account = crate::models::Account::new(
            "agy-acc-1".to_string(),
            "agy-user@example.com".to_string(),
            token,
        );

        let hub_dir = gemini_dir.join("antigravity");
        std::fs::create_dir_all(&hub_dir).unwrap();
        let hub_path = hub_dir.join("antigravity-oauth-token");
        std::fs::write(&hub_path, "existing Hub credentials").unwrap();

        // An agy switch can run the shared file writer as part of the keyring
        // write before it writes the dedicated CLI token. WSL uses Shared too.
        write_to_file_credentials_to_dir(&gemini_dir, &account, FileCredentialTarget::Shared)
            .unwrap();
        write_to_file_credentials_to_dir(&gemini_dir, &account, FileCredentialTarget::AgyCli)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(hub_path).unwrap(),
            "existing Hub credentials"
        );

        let agy_cli_token_path = gemini_dir
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        assert!(agy_cli_token_path.exists());
        let content = std::fs::read_to_string(&agy_cli_token_path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(json["token"]["refresh_token"], "1//agy_refresh_token");
    }

    #[test]
    fn test_classic_sqlite_dual_write_preserves_and_updates_state_db() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("state.vscdb");

        // 初始化模拟 SQLite 数据库，包含初始旧数据
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ItemTable (key, value) VALUES ('antigravityAuthStatus', 'old_auth_data')",
                [],
            )
            .unwrap();
        }

        let backup_path = db_path.with_extension("vscdb.backup");
        let _ = std::fs::copy(&db_path, &backup_path);
        assert!(backup_path.exists());

        // 注入新凭证与机器 ID
        let inject_res = crate::modules::db::inject_token(
            &db_path,
            "ya29.new_classic_token",
            "1//new_classic_refresh",
            1893456000,
            "new-classic@example.com",
            true,
            None,
            None,
            None,
            Some("classic"),
        );
        assert!(inject_res.is_ok());

        let machine_res =
            crate::modules::db::write_service_machine_id(&db_path, "test-mac-machine-id");
        assert!(machine_res.is_ok());

        // 验证主数据库已正确写入新 Token、用户状态、引导状态与机器指纹
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let oauth_token_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ItemTable WHERE key = 'antigravityUnifiedStateSync.oauthToken'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(oauth_token_count, 1);

        let user_status_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ItemTable WHERE key = 'antigravityUnifiedStateSync.userStatus'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(user_status_count, 1);

        let onboarding_val: String = conn
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'antigravityOnboarding'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(onboarding_val, "true");

        let machine_val: String = conn
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'telemetry.serviceMachineId'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(machine_val, "test-mac-machine-id");

        // 验证备份数据库保留了原始内容且未被污染
        let backup_conn = rusqlite::Connection::open(&backup_path).unwrap();
        let backup_oauth_count: i64 = backup_conn
            .query_row(
                "SELECT COUNT(*) FROM ItemTable WHERE key = 'antigravityUnifiedStateSync.oauthToken'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            backup_oauth_count, 0,
            "Backup DB must not contain newly injected oauthToken"
        );

        let backup_machine_count: i64 = backup_conn
            .query_row(
                "SELECT COUNT(*) FROM ItemTable WHERE key = 'telemetry.serviceMachineId'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            backup_machine_count, 0,
            "Backup DB must not contain newly injected machine ID"
        );

        let backup_old_auth: String = backup_conn
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'antigravityAuthStatus'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(backup_old_auth, "old_auth_data");
    }

    #[test]
    fn test_read_from_file_credentials_priority_hierarchy() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let gemini_dir = temp_dir.path().join(".gemini");
        std::fs::create_dir_all(gemini_dir.join("antigravity-cli")).unwrap();

        let agy_account = crate::models::Account::new(
            "agy-1".to_string(),
            "agy@example.com".to_string(),
            crate::models::TokenData::new(
                "ya29.agy_acc".to_string(),
                "1//agy_refresh".to_string(),
                3600,
                Some("agy@example.com".to_string()),
                None,
                None,
                true,
                None,
            ),
        );
        let standalone_account = crate::models::Account::new(
            "standalone-1".to_string(),
            "standalone@example.com".to_string(),
            crate::models::TokenData::new(
                "ya29.standalone_acc".to_string(),
                "1//standalone_refresh".to_string(),
                3600,
                Some("standalone@example.com".to_string()),
                None,
                None,
                true,
                None,
            ),
        );

        // 1. 同时写入 CLI 凭据与 Standalone 凭据，验证 CLI 凭据优先级最高
        let _ = write_to_file_credentials_to_dir(
            &gemini_dir,
            &agy_account,
            FileCredentialTarget::AgyCli,
        );
        // 覆盖 standalone 凭据为不同值
        let _ = write_to_file_credentials_to_dir(
            &gemini_dir,
            &standalone_account,
            FileCredentialTarget::Shared,
        );
        // 此时 antigravity-cli/antigravity-oauth-token 为 agy_refresh，jetski-standalone-oauth-token 为 standalone_refresh
        let cred = read_from_file_credentials_from_dir(&gemini_dir).unwrap();
        assert_eq!(
            cred.refresh_token, "1//agy_refresh",
            "CLI credentials must have highest priority over standalone"
        );

        // 2. 移除 CLI 凭据后，验证 jetski-standalone-oauth-token 优于 oauth_creds.json
        std::fs::remove_file(
            gemini_dir
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
        )
        .unwrap();
        let cred_standalone = read_from_file_credentials_from_dir(&gemini_dir).unwrap();
        assert_eq!(
            cred_standalone.refresh_token, "1//standalone_refresh",
            "Standalone oauth token must take priority over oauth_creds.json"
        );

        // 3. 移除 standalone 凭据后，验证回退到 oauth_creds.json
        std::fs::remove_file(gemini_dir.join("jetski-standalone-oauth-token")).unwrap();
        let cred_oauth = read_from_file_credentials_from_dir(&gemini_dir).unwrap();
        assert_eq!(
            cred_oauth.refresh_token, "1//standalone_refresh",
            "Should fallback to oauth_creds.json when standalone token missing"
        );

        // 4. 全部移除后，验证返回明确的错误
        std::fs::remove_file(gemini_dir.join("oauth_creds.json")).unwrap();
        let cred_err = read_from_file_credentials_from_dir(&gemini_dir);
        assert!(
            cred_err.is_err(),
            "Must return error when no credential files exist"
        );
    }

    #[test]
    fn test_classic_sqlite_injection_failure_handling() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let corrupt_db_path = temp_dir.path().join("corrupted_state.vscdb");

        // 写入损坏的非 SQLite 文件
        std::fs::write(&corrupt_db_path, b"not a valid sqlite database header").unwrap();

        let inject_res = crate::modules::db::inject_token(
            &corrupt_db_path,
            "ya29.token",
            "1//refresh",
            1893456000,
            "corrupt@example.com",
            true,
            None,
            None,
            None,
            Some("classic"),
        );

        // 必须优雅返回 Err 而不是 panic
        assert!(
            inject_res.is_err(),
            "Injecting token into corrupted DB must return Err gracefully"
        );
    }

    #[test]
    fn test_is_acp_target_aliases() {
        assert!(is_acp_target(Some("acp")));
        assert!(is_acp_target(Some("plugin")));
        assert!(is_acp_target(Some("ide-plugin")));
        assert!(!is_acp_target(Some("ide")));
        assert!(!is_acp_target(Some("agy")));
        assert!(!is_acp_target(Some("classic")));
        assert!(!is_acp_target(None));
    }

    struct KeychainBackupGuard {
        #[cfg(target_os = "macos")]
        service: &'static str,
        #[cfg(target_os = "macos")]
        account: &'static str,
        #[cfg(target_os = "macos")]
        original_val: Option<String>,
    }

    impl KeychainBackupGuard {
        fn new(service: &'static str, account: &'static str) -> Self {
            #[cfg(target_os = "macos")]
            {
                if std::env::var("GEMINI_HOME").is_ok() {
                    return Self {
                        service,
                        account,
                        original_val: None,
                    };
                }
                let original_val =
                    match read_macos_keychain_generic_password(service, account, true) {
                        KeychainLookupOutcome::Found(val) => Some(val),
                        _ => None,
                    };
                Self {
                    service,
                    account,
                    original_val,
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (service, account);
                Self {}
            }
        }
    }

    impl Drop for KeychainBackupGuard {
        fn drop(&mut self) {
            #[cfg(target_os = "macos")]
            {
                if std::env::var("GEMINI_HOME").is_ok() {
                    return;
                }
                if let Some(val) = &self.original_val {
                    let _ = write_macos_keychain_generic_password(self.service, self.account, val);
                } else {
                    macos_keychain_ffi::delete_generic_password(self.service, self.account);
                }
                invalidate_system_keychain_cache(self.service, self.account);
            }
        }
    }

    #[test]
    fn test_write_and_read_acp_credentials() {
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let tmp_dir = std::env::temp_dir().join(format!("agy_acp_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
        std::env::set_var("GEMINI_HOME", &tmp_dir);
        let _keychain_guard = KeychainBackupGuard::new("gemini", "antigravity-acp");

        let token = crate::models::TokenData::new(
            "ya29.test_access_token".to_string(),
            "1//test_acp_refresh_token_999".to_string(),
            3600,
            Some("acp-user@example.com".to_string()),
            Some("test-gcp-project-id".to_string()),
            None,
            true,
            None,
        );
        let account = crate::models::Account::new(
            "acc-acp-1".to_string(),
            "acp-user@example.com".to_string(),
            token,
        );

        write_to_acp_credentials(&account).expect("write_to_acp_credentials should succeed");

        let acp_dir = tmp_dir.join("antigravity-acp");
        let token_path = acp_dir.join("acp_token.json");
        let settings_path = acp_dir.join("settings.json");
        assert!(token_path.exists(), "acp_token.json should exist");
        assert!(settings_path.exists(), "settings.json should exist");

        let settings_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&settings_path).expect("read settings.json"),
        )
        .expect("parse settings.json");
        assert_eq!(
            settings_json
                .get("auth")
                .and_then(|a| a.get("type"))
                .and_then(|t| t.as_str()),
            Some("oauth-personal")
        );

        let state = read_acp_credentials().expect("read_acp_credentials should succeed");
        assert_eq!(state.refresh_token, "1//test_acp_refresh_token_999");
        assert_eq!(state.project_id.as_deref(), Some("test-gcp-project-id"));

        let scanned = read_antigravity_acp_credentials();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].refresh_token, "1//test_acp_refresh_token_999");

        std::env::remove_var("GEMINI_HOME");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_resolve_account_summary_in_index_acp_round_robin() {
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![
                crate::models::AccountSummary {
                    id: "id-1".to_string(),
                    email: "user1@example.com".to_string(),
                    name: None,
                    disabled: false,
                    proxy_disabled: false,
                    protected_models: std::collections::HashSet::new(),
                    created_at: 0,
                    last_used: 0,
                },
                crate::models::AccountSummary {
                    id: "id-2".to_string(),
                    email: "user2@example.com".to_string(),
                    name: None,
                    disabled: false,
                    proxy_disabled: false,
                    protected_models: std::collections::HashSet::new(),
                    created_at: 0,
                    last_used: 0,
                },
            ],
            current_account_id: Some("id-1".to_string()),
            current_target_ide: Some("acp".to_string()),
            current_classic_account_id: Some("id-1".to_string()),
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("id-2".to_string()),
        };

        let next_for_acp =
            crate::modules::account::resolve_account_summary_in_index(&index, None, Some("acp"))
                .expect("resolve next for acp");
        assert_eq!(next_for_acp.id, "id-1");

        let next_for_plugin_alias = crate::modules::account::resolve_account_summary_in_index(
            &index,
            None,
            Some("ide-plugin"),
        )
        .expect("resolve next for ide-plugin");
        assert_eq!(next_for_plugin_alias.id, "id-1");
    }

    #[test]
    fn test_classify_macos_security_failure_distinguishes_not_found_and_denied() {
        assert_eq!(
            classify_macos_security_failure(
                Some(44),
                "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain."
            ),
            KeychainLookupOutcome::NotFound
        );
        assert!(matches!(
            classify_macos_security_failure(
                Some(128),
                "security: SecKeychainSearchCopyNext: User canceled the operation."
            ),
            KeychainLookupOutcome::Denied(_)
        ));
        assert!(matches!(
            classify_macos_security_failure(
                Some(36),
                "security: SecKeychainSearchCopyNext: User interaction is not allowed."
            ),
            KeychainLookupOutcome::Denied(_)
        ));
        assert!(matches!(
            classify_macos_security_failure(Some(51), "Authentication failed."),
            KeychainLookupOutcome::Denied(_)
        ));
    }

    #[test]
    fn test_keychain_read_coordinator_caches_coalesces_cooldowns_and_invalidates() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let coordinator = KeychainReadCoordinator::new(Duration::from_secs(60), None);
        let calls = AtomicUsize::new(0);

        // First call populates the cache
        let first = coordinator.read_with("gemini", "antigravity", false, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Found("token-v1".to_string())
        });
        assert_eq!(first, KeychainLookupOutcome::Found("token-v1".to_string()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Second passive read hits cache without re-invoking security
        let second = coordinator.read_with("gemini", "antigravity", false, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Found("token-v2".to_string())
        });
        assert_eq!(second, KeychainLookupOutcome::Found("token-v1".to_string()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Denial stays suppressed for passive readers until explicit invalidate() or bypass_cache
        coordinator.invalidate("gemini", "antigravity");
        let denied = coordinator.read_with("gemini", "antigravity", false, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Denied("User canceled".to_string())
        });
        assert!(matches!(denied, KeychainLookupOutcome::Denied(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let during_suppression = coordinator.read_with("gemini", "antigravity", false, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Found("should-not-run".to_string())
        });
        assert!(matches!(
            during_suppression,
            KeychainLookupOutcome::Denied(_)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Explicit bypass_cache=true still probes and updates the slot even when sticky
        let forced = coordinator.read_with("gemini", "antigravity", true, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Found("token-v2".to_string())
        });
        assert_eq!(forced, KeychainLookupOutcome::Found("token-v2".to_string()));
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // Active write invalidation clears prior state
        coordinator.invalidate("gemini", "antigravity");
        let refreshed = coordinator.read_with("gemini", "antigravity", true, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Found("token-v3".to_string())
        });
        assert_eq!(
            refreshed,
            KeychainLookupOutcome::Found("token-v3".to_string())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);

        // Finite cooldown mode suppresses during TTL=0? Verify finite Duration(0) allows retry
        let finite =
            KeychainReadCoordinator::new(Duration::from_secs(60), Some(Duration::from_secs(0)));
        let _ = finite.read_with("gemini", "antigravity", false, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Denied("transient".to_string())
        });
        let retried = finite.read_with("gemini", "antigravity", false, || {
            calls.fetch_add(1, Ordering::SeqCst);
            KeychainLookupOutcome::Found("ok".to_string())
        });
        assert_eq!(retried, KeychainLookupOutcome::Found("ok".to_string()));
        assert_eq!(calls.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn test_switch_acp_account_e2e_flow_and_project_id_preservation() {
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let tmp_dir = std::env::temp_dir().join(format!("agy_acp_e2e_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
        std::env::set_var("GEMINI_HOME", &tmp_dir);
        let _keychain_guard = KeychainBackupGuard::new("gemini", "antigravity-acp");

        let token1 = crate::models::TokenData::new(
            "ya29.test_acp_token_1".to_string(),
            "1//test_acp_rt_1".to_string(),
            3600,
            Some("user1@example.com".to_string()),
            Some("project-alpha-123".to_string()),
            None,
            true,
            None,
        );
        let account1 = crate::models::Account::new(
            "acc-1".to_string(),
            "user1@example.com".to_string(),
            token1,
        );

        // 1. 切换到 account1
        let switch_res1 = switch_acp_account(&account1);
        assert!(switch_res1.is_ok(), "First switch must succeed");

        let state1 = read_acp_credentials().expect("Must read account1 credentials");
        assert_eq!(state1.refresh_token, "1//test_acp_rt_1");
        assert_eq!(state1.project_id.as_deref(), Some("project-alpha-123"));

        // 验证物理文件包含 aicode scope
        let token_file = tmp_dir.join("antigravity-acp").join("acp_token.json");
        assert!(token_file.exists());
        let file_content = std::fs::read_to_string(&token_file).unwrap();
        let json_val: serde_json::Value = serde_json::from_str(&file_content).unwrap();
        let scopes = json_val["scopes"]
            .as_array()
            .expect("scopes must be an array");
        assert!(
            scopes.iter().any(|s| s.as_str() == Some("https://www.googleapis.com/auth/aicode")),
            "acp_token.json must strictly contain https://www.googleapis.com/auth/aicode scope for agy_acp_server"
        );

        // 2. 模拟 account1 凭证更新（无显式 project_id 时，必须继承同 refresh_token 已有的 project_id）
        let token1_no_proj = crate::models::TokenData::new(
            "ya29.test_acp_token_1_refreshed".to_string(),
            "1//test_acp_rt_1".to_string(),
            3600,
            Some("user1@example.com".to_string()),
            None, // 没有显式 project_id
            None,
            true,
            None,
        );
        let account1_refreshed = crate::models::Account::new(
            "acc-1".to_string(),
            "user1@example.com".to_string(),
            token1_no_proj,
        );
        write_to_acp_credentials(&account1_refreshed).expect("credential re-write must succeed");
        let state1_preserved = read_acp_credentials().expect("Must read refreshed credentials");
        assert_eq!(
            state1_preserved.project_id.as_deref(),
            Some("project-alpha-123"),
            "Project ID must be preserved when existing file has the same refresh token"
        );

        // 3. 切换到全新 account2（带不同 project_id）
        let token2 = crate::models::TokenData::new(
            "ya29.test_acp_token_2".to_string(),
            "1//test_acp_rt_2".to_string(),
            3600,
            Some("user2@example.com".to_string()),
            Some("project-beta-456".to_string()),
            None,
            true,
            None,
        );
        let account2 = crate::models::Account::new(
            "acc-2".to_string(),
            "user2@example.com".to_string(),
            token2,
        );
        let switch_res2 = switch_acp_account(&account2);
        assert!(switch_res2.is_ok(), "Second switch must succeed");

        let state2 = read_acp_credentials().expect("Must read account2 credentials");
        assert_eq!(state2.refresh_token, "1//test_acp_rt_2");
        assert_eq!(state2.project_id.as_deref(), Some("project-beta-456"));

        std::env::remove_var("GEMINI_HOME");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn system_integration_handles_wsl_sync_dispatch_and_desktop_targets() {
        fn check_handles(
            integration: &(impl SystemIntegration + ?Sized),
            target_ide: Option<&str>,
        ) -> bool {
            integration.handles_wsl_sync(target_ide)
        }

        assert!(!check_handles(&HeadlessIntegration, None));
        assert!(!check_handles(&HeadlessIntegration, Some("ide")));
        assert!(!check_handles(&CliIntegration, None));
        assert!(!check_handles(&CliIntegration, Some("agy")));
        assert!(!check_handles(&SystemManager::Headless, None));
        assert!(!check_handles(&SystemManager::Cli, Some("ide")));

        assert!(desktop_handles_wsl_sync(None));
        assert!(desktop_handles_wsl_sync(Some("ide")));
        assert!(desktop_handles_wsl_sync(Some("classic")));
        assert!(!desktop_handles_wsl_sync(Some("agy")));
        assert!(!desktop_handles_wsl_sync(Some("acp")));
        assert!(!desktop_handles_wsl_sync(Some("plugin")));
        assert!(!desktop_handles_wsl_sync(Some("ide-plugin")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_macos_keychain_large_payload_over_4kb_roundtrip() {
        let service = format!("antigravity-test-large-payload-{}", uuid::Uuid::new_v4());
        let account = "large-oauth-blob";
        let payload = format!("go-keyring-base64:{}", "A".repeat(10_000));

        match write_macos_keychain_generic_password(&service, account, &payload) {
            Ok(()) => {
                let outcome = read_macos_keychain_generic_password(&service, account, true);
                macos_keychain_ffi::delete_generic_password(&service, account);
                assert_eq!(outcome, KeychainLookupOutcome::Found(payload));
            }
            Err(e) => {
                // In non-interactive test environments where the default keychain is locked or
                // requires authorization for ad-hoc test binaries, ScopedNoKeychainUi must
                // cleanly suppress the prompt without modal dialogs or deadlocks.
                assert!(
                    e.contains("-25293")
                        || e.contains("-25308")
                        || e.contains("-128")
                        || e.contains("failed"),
                    "Unexpected Keychain write failure: {}",
                    e
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_macos_keychain_apple_tool_and_sub_4kb_roundtrip_without_ui_prompt() {
        let service = format!("antigravity-test-sub4k-{}", uuid::Uuid::new_v4());
        let account = "agy-oauth-token";
        let payload = format!("go-keyring-base64:{}", "B".repeat(2_400));

        match write_macos_keychain_generic_password(&service, account, &payload) {
            Ok(()) => {
                let cli_read = Command::new("/usr/bin/security")
                    .args(["find-generic-password", "-s", &service, "-a", account, "-w"])
                    .output()
                    .expect("security find-generic-password should run");
                assert!(
                    cli_read.status.success(),
                    "security CLI should read item without prompting: stderr={}",
                    String::from_utf8_lossy(&cli_read.stderr)
                );
                assert_eq!(String::from_utf8_lossy(&cli_read.stdout).trim(), payload);

                let app_read = read_macos_keychain_generic_password(&service, account, true);
                let _ = Command::new("/usr/bin/security")
                    .args(["delete-generic-password", "-s", &service, "-a", account])
                    .output();
                macos_keychain_ffi::delete_generic_password(&service, account);

                assert_eq!(app_read, KeychainLookupOutcome::Found(payload));
            }
            Err(e) => {
                assert!(
                    e.contains("-25293")
                        || e.contains("-25308")
                        || e.contains("-128")
                        || e.contains("failed"),
                    "Unexpected Keychain write failure: {}",
                    e
                );
            }
        }
    }

    #[test]
    fn test_classify_linux_secret_tool_failure_distinguishes_not_found_warnings_from_denied() {
        assert_eq!(
            classify_linux_secret_tool_failure(Some(1), ""),
            KeychainLookupOutcome::NotFound
        );
        assert_eq!(
            classify_linux_secret_tool_failure(
                Some(1),
                "(secret-tool:4210): dbind-WARNING **: 03:10:00.000: Couldn't connect to accessibility bus\nGtk-WARNING **: cannot open display"
            ),
            KeychainLookupOutcome::NotFound
        );
        assert_eq!(
            classify_linux_secret_tool_failure(Some(1), "secret-tool: Item not found"),
            KeychainLookupOutcome::NotFound
        );
        assert!(matches!(
            classify_linux_secret_tool_failure(
                Some(1),
                "secret-tool: Cannot unlock keyring: user cancelled prompt"
            ),
            KeychainLookupOutcome::Denied(_)
        ));
        assert!(matches!(
            classify_linux_secret_tool_failure(
                Some(1),
                "The name org.freedesktop.secrets was not provided by any .service files"
            ),
            KeychainLookupOutcome::Denied(_)
        ));
        assert!(matches!(
            classify_linux_secret_tool_failure(
                Some(1),
                "secret-tool: Cannot autolaunch D-Bus without X11 $DISPLAY"
            ),
            KeychainLookupOutcome::Denied(_)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_macos_keychain_overwrite_apple_tool_item_and_passive_read_never_prompts() {
        if !macos_keychain_ffi::is_default_keychain_unlocked(true) {
            return;
        }
        let service = format!("antigravity-test-apple-tool-{}", uuid::Uuid::new_v4());
        let account = "agy-oauth-token";

        // Seed an `apple-tool:`-only item (no `-A`) simulating `agy` CLI (go-keyring).
        let seed = Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-s",
                &service,
                "-a",
                account,
                "-w",
                "agy-cli-only-token",
            ])
            .output()
            .expect("security add-generic-password should run");
        assert!(
            seed.status.success(),
            "failed to seed apple-tool item: {}",
            String::from_utf8_lossy(&seed.stderr)
        );

        // 1. Passive read on a verified unlocked `apple-tool:` item trusting `/usr/bin/security`
        // must succeed without prompting and serve subsequent passive reads from cache.
        let passive_first = read_macos_keychain_generic_password(&service, account, false);
        assert_eq!(
            passive_first,
            KeychainLookupOutcome::Found("agy-cli-only-token".to_string()),
            "verified apple-tool item should be readable passively via preflight-gated /usr/bin/security without prompting"
        );
        let passive_second = read_macos_keychain_generic_password(&service, account, false);
        assert_eq!(passive_second, passive_first);

        // 2. Writing from Antigravity Tools must cleanly replace the `apple-tool:` item
        // without `-U` changeAcl deadlocks.
        write_macos_keychain_generic_password(&service, account, "updated-by-manager")
            .expect("overwrite of apple-tool item should succeed");

        // 3. Both passive read (cache invalidated on write), authoritative read (`bypass_cache = true`),
        // and `security` CLI must all read the updated secret without prompting.
        let passive_after = read_macos_keychain_generic_password(&service, account, false);
        assert_eq!(
            passive_after,
            KeychainLookupOutcome::Found("updated-by-manager".to_string()),
            "passive read after write should reflect updated apple-tool item without prompting"
        );

        let auth_read = read_macos_keychain_generic_password(&service, account, true);
        let cli_read = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", &service, "-a", account, "-w"])
            .output()
            .expect("security find-generic-password should run");

        let _ = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &service, "-a", account])
            .output();
        macos_keychain_ffi::delete_generic_password(&service, account);
        invalidate_system_keychain_cache(&service, account);

        assert_eq!(
            auth_read,
            KeychainLookupOutcome::Found("updated-by-manager".to_string())
        );
        assert!(
            cli_read.status.success(),
            "security CLI should read updated item without prompting: stderr={}",
            String::from_utf8_lossy(&cli_read.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&cli_read.stdout).trim(),
            "updated-by-manager"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_macos_keychain_cdhash_only_item_blocks_security_cli_fallback_without_prompt() {
        if !macos_keychain_ffi::is_default_keychain_unlocked(true) {
            return;
        }
        let service = format!("antigravity-test-cdhash-acl-{}", uuid::Uuid::new_v4());
        let account = "agy-oauth-token";

        // Writing directly via native FFI causes macOS XARA to stamp `cdhash:` without `apple-tool:`.
        macos_keychain_ffi::write_generic_password(&service, account, "ffi-cdhash-only-secret")
            .expect("native FFI Keychain write should succeed");

        // Preflight must refuse `/usr/bin/security` fallback on a `cdhash:`-only item
        // so another binary's `cdhash:` entry can never trigger a XARA prompt on authoritative read.
        assert!(
            !macos_keychain_ffi::can_read_via_security_cli_without_prompt(&service, account),
            "cdhash-only item must block /usr/bin/security fallback"
        );

        // Re-writing via `write_macos_keychain_generic_password` (`security -i`) restores `apple-tool:`
        // so both `/usr/bin/security` preflight and authoritative reads succeed without prompting.
        write_macos_keychain_generic_password(&service, account, "apple-tool-secret")
            .expect("sub-3.9KB security -i write should succeed");
        assert!(
            macos_keychain_ffi::can_read_via_security_cli_without_prompt(&service, account),
            "apple-tool item written via security -i must pass /usr/bin/security preflight"
        );
        let auth_read = read_macos_keychain_generic_password(&service, account, true);

        macos_keychain_ffi::delete_generic_password(&service, account);
        invalidate_system_keychain_cache(&service, account);

        assert_eq!(
            auth_read,
            KeychainLookupOutcome::Found("apple-tool-secret".to_string())
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn dual_channel_switch_uses_matching_unified_grant_without_changing_primary() {
        use crate::models::{Account, TokenData};
        let unified = TokenData::new(
            "unified-at".into(),
            "unified-rt".into(),
            3600,
            None,
            None,
            None,
            false,
            Some("unified-id".into()),
        )
        .with_oauth_client_key(Some("antigravity_unified".into()));
        let mut legacy = TokenData::new(
            "legacy-at".into(),
            "legacy-rt".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some("antigravity_enterprise".into()));
        legacy.merge_authorization(&unified);
        let account = Account::new("test".into(), "test@example.invalid".into(), legacy);
        let state = std::cell::RefCell::new(r#"{"token":{},"other":42}"#.to_owned());
        sync_unified_with(
            &account,
            false,
            || Ok(Some(state.borrow().clone())),
            |v, existed| {
                assert!(existed);
                *state.borrow_mut() = v.to_owned();
                Ok(())
            },
        )
        .unwrap();
        let written: serde_json::Value = serde_json::from_str(&state.borrow()).unwrap();
        assert_eq!(written["token"]["access_token"], "unified-at");
        assert_eq!(written["token"]["refresh_token"], "unified-rt");
        assert_eq!(written["id_token"], "unified-id");
        assert_eq!(written["other"], 42);
        assert_eq!(account.token.access_token, "legacy-at");
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    #[test]
    fn unified_session_activation_requires_a_verified_credential() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".gemini/antigravity-unified-session");
        for host_uses_unified in [None, Some(false)] {
            sync_unified_session(&path, host_uses_unified, || {
                panic!("legacy slot must remain untouched")
            })
            .unwrap();
        }
        assert!(sync_unified_session(&path, Some(true), || Err("locked".into())).is_err());
        assert!(!path.exists());

        // Legacy-only 107 accounts must NEVER be written into Slot 1.
        let legacy_107 = crate::models::TokenData::new(
            "legacy-at".into(),
            "legacy-rt".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some("antigravity_enterprise".into()));
        let legacy_account =
            Account::new("legacy".into(), "legacy@example.invalid".into(), legacy_107);
        assert!(sync_unified_with(
            &legacy_account,
            false,
            || Ok(None),
            |_, _| panic!("must not write legacy 107 token into Slot 1")
        )
        .is_err());

        // Real 884 Unified accounts create Slot 1 with `auth_method: "consumer"` and activate the marker last.
        let t = crate::models::TokenData::new(
            "mock-at".into(),
            "mock-rt".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(
            crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.into(),
        ));
        let account = Account::new("example".into(), "test@example.invalid".into(), t);
        let state = std::cell::RefCell::new(None::<String>);
        sync_unified_session(&path, Some(true), || {
            sync_unified_with(
                &account,
                false,
                || Ok(state.borrow().clone()),
                |payload, existed| {
                    assert!(!existed);
                    assert!(!path.exists());
                    *state.borrow_mut() = Some(payload.into());
                    Ok(())
                },
            )
        })
        .unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(state.borrow().as_ref().unwrap()).unwrap();
        assert_eq!(saved["auth_method"], "consumer");
        assert_eq!(saved["unified"], true);
        assert_eq!(saved["token"]["access_token"], "mock-at");
        assert!(path.is_file());
        fs::write(&path, "keep").unwrap();
        sync_unified_session(&path, None, || Ok(())).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep");
        sync_unified_session(&path, Some(false), || panic!("old host")).unwrap();
        assert!(requires_unified_classic_full_restart(
            Some("classic"),
            false,
            Some("2.40.0"),
            false,
            false
        ));

        // GCP 884 fresh template omits unverified `auth_method` while stamping `unified: true`.
        let gcp_token = crate::models::TokenData::new(
            "gcp-at".into(),
            "gcp-rt".into(),
            3600,
            None,
            Some("corp-project".into()),
            None,
            true,
            None,
        )
        .with_oauth_client_key(Some(crate::modules::oauth::BUILTIN_GCP_CLIENT_KEY.into()));
        let gcp_account = Account::new("gcp".into(), "gcp@example.invalid".into(), gcp_token);
        let gcp_state = std::cell::RefCell::new(None::<String>);
        sync_unified_with(
            &gcp_account,
            false,
            || Ok(gcp_state.borrow().clone()),
            |payload, existed| {
                assert!(!existed);
                *gcp_state.borrow_mut() = Some(payload.into());
                Ok(())
            },
        )
        .unwrap();
        let gcp_saved: serde_json::Value =
            serde_json::from_str(gcp_state.borrow().as_ref().unwrap()).unwrap();
        assert!(gcp_saved.get("auth_method").is_none());
        assert_eq!(gcp_saved["unified"], true);
    }

    #[test]
    fn slotted_storage_action_matrix_and_remove_unified_ordering() {
        assert_eq!(
            resolve_unified_slot_action(true, Some(true), false),
            UnifiedSlotAction::SaveUnified
        );
        assert_eq!(
            resolve_unified_slot_action(true, None, true),
            UnifiedSlotAction::SaveUnified
        );
        assert_eq!(
            resolve_unified_slot_action(true, Some(false), false),
            UnifiedSlotAction::Noop
        );
        assert_eq!(
            resolve_unified_slot_action(true, Some(false), true),
            UnifiedSlotAction::Noop
        );
        assert_eq!(
            resolve_unified_slot_action(false, Some(true), false),
            UnifiedSlotAction::RemoveUnified
        );
        assert_eq!(
            resolve_unified_slot_action(false, None, true),
            UnifiedSlotAction::RemoveUnified
        );
        assert_eq!(
            resolve_unified_slot_action(false, Some(false), true),
            UnifiedSlotAction::RemoveUnified
        );
        assert_eq!(
            resolve_unified_slot_action(false, Some(false), false),
            UnifiedSlotAction::Noop
        );

        let dir = tempfile::tempdir().unwrap();
        let gemini = dir.path().join(".gemini");
        fs::create_dir_all(&gemini).unwrap();
        let marker = gemini.join(crate::modules::credential_contract::UNIFIED_SESSION_MARKER);
        let unified_file =
            gemini.join(crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE);
        let legacy_file = gemini.join(crate::modules::credential_contract::STANDALONE_TOKEN_FILE);
        fs::write(&marker, b"").unwrap();
        fs::write(&unified_file, b"{}").unwrap();
        fs::write(&legacy_file, b"keep-slot-0").unwrap();

        let deleted = std::cell::Cell::new(false);
        remove_unified_session_at(&gemini, || {
            // Marker and Slot 1 fallback file MUST be gone before keyring deletion runs.
            assert!(!marker.exists());
            assert!(!unified_file.exists());
            deleted.set(true);
            Ok(())
        });
        assert!(deleted.get());
        assert_eq!(fs::read_to_string(&legacy_file).unwrap(), "keep-slot-0");

        // `credential-user-scope` cleanup handles file, case-variant alias, directory, and missing entries.
        let scope_file = dir.path().join("antigravity/credential-user-scope");
        let scope_case_alias = dir.path().join("Antigravity/credential-user-scope");
        let scope_dir = dir
            .path()
            .join("scope_dir_case/Antigravity/credential-user-scope");
        let missing = dir.path().join("missing/credential-user-scope");
        fs::create_dir_all(scope_file.parent().unwrap()).unwrap();
        fs::write(&scope_file, b"u1234").unwrap();
        fs::create_dir_all(&scope_dir).unwrap();
        fs::write(scope_dir.join("child"), b"x").unwrap();
        clear_credential_user_scope_paths(&[
            scope_file.clone(),
            scope_case_alias.clone(),
            scope_dir.clone(),
            missing,
        ]);
        assert!(!scope_file.exists());
        assert!(!scope_case_alias.exists());
        assert!(!scope_dir.exists());

        // `agy.version.json` parsing helper
        let ver_file = dir.path().join("agy.version.json");
        fs::write(&ver_file, r#"{"version":"1.6.1"}"#).unwrap();
        assert_eq!(
            read_agy_cli_version_from_file(&ver_file).as_deref(),
            Some("1.6.1")
        );

        // `write_to_file_credentials_to_dir` writes `-unified` only when account holds an 884 grant.
        let file_dir = dir.path().join("file_slots");
        let legacy_acc = Account::new(
            "l".into(),
            "l@example.invalid".into(),
            crate::models::TokenData::new(
                "at-107".into(),
                "rt-107".into(),
                3600,
                None,
                None,
                None,
                false,
                None,
            )
            .with_oauth_client_key(Some("antigravity_enterprise".into())),
        );
        write_to_file_credentials_to_dir(&file_dir, &legacy_acc, FileCredentialTarget::HubDesktop)
            .unwrap();
        assert!(file_dir
            .join(crate::modules::credential_contract::STANDALONE_TOKEN_FILE)
            .exists());
        assert!(!file_dir
            .join(crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE)
            .exists());

        let unified_acc = Account::new(
            "u".into(),
            "u@example.invalid".into(),
            crate::models::TokenData::new(
                "at-884".into(),
                "rt-884".into(),
                3600,
                None,
                None,
                None,
                false,
                Some("id-884".into()),
            )
            .with_oauth_client_key(Some(
                crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.into(),
            )),
        );
        write_to_file_credentials_to_dir(&file_dir, &unified_acc, FileCredentialTarget::HubDesktop)
            .unwrap();
        let unified_raw = fs::read_to_string(
            file_dir.join(crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE),
        )
        .unwrap();
        let unified_json: serde_json::Value = serde_json::from_str(&unified_raw).unwrap();
        assert_eq!(unified_json["unified"], true);
        assert_eq!(unified_json["auth_method"], "consumer");
        assert_eq!(unified_json["token"]["refresh_token"], "rt-884");
        assert_eq!(unified_json["id_token"], "id-884");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_unified_app_keyring_sync_preserves_metadata_and_rejects_failed_writes() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use std::cell::RefCell;

        let token = crate::models::TokenData::new(
            "ya29.test-access".to_string(),
            "1//test-refresh".to_string(),
            3600,
            Some("new@example.com".to_string()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(
            crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.into(),
        ));
        let account =
            crate::models::Account::new("acc-1".to_string(), "new@example.com".to_string(), token);

        let original = serde_json::json!({
            "token": {"access_token": "old", "refresh_token": "old", "extra": "keep"},
            "id_token_email": "old@example.com",
            "unified": true,
            "writer_id": "client"
        });
        let initial = format!(
            "go-keyring-base64:{}",
            STANDARD.encode(original.to_string())
        );
        let state = RefCell::new(Some(initial));

        sync_unified_with(
            &account,
            true,
            || Ok(state.borrow().clone()),
            |val, existed| {
                assert!(existed);
                *state.borrow_mut() = Some(val.to_string());
                Ok(())
            },
        )
        .expect("unified sync should succeed");

        let written = state.borrow().clone().unwrap();
        let decoded = String::from_utf8(
            STANDARD
                .decode(written.strip_prefix("go-keyring-base64:").unwrap())
                .unwrap(),
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
        assert_eq!(parsed["token"]["access_token"], "ya29.test-access");
        assert_eq!(parsed["token"]["refresh_token"], "1//test-refresh");
        assert_eq!(parsed["token"]["extra"], "keep");
        assert_eq!(parsed["id_token_email"], "new@example.com");
        assert_eq!(parsed["unified"], true);
        assert_eq!(parsed["writer_id"], "client");

        assert!(sync_unified_with(
            &account,
            true,
            || Err("denied".into()),
            |_, _| panic!("must not write on denied read")
        )
        .is_err());

        assert!(sync_unified_with(
            &account,
            true,
            || Ok(Some("invalid".into())),
            |_, _| panic!("must not write"),
        )
        .is_err());

        assert!(!uses_unified_app_keyring("2.37.0"));
        assert!(uses_unified_app_keyring("2.40.0"));
        assert!(uses_unified_app_keyring("2.41.1"));
        assert!(sync_unified_with(
            &account,
            true,
            || Ok(Some(r#"{"token":{}}"#.to_owned())),
            |_, _| Err("denied".to_string()),
        )
        .is_err());

        assert!(sync_unified_with(
            &account,
            true,
            || Ok(Some("{\"token\":{}}".into())),
            |_, _| Ok(()),
        )
        .is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_unified_app_keyring_sync_uses_isolated_macos_keychain() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use std::process::Command;

        struct TestKeychain(std::path::PathBuf);
        impl Drop for TestKeychain {
            fn drop(&mut self) {
                let _ = Command::new("security")
                    .arg("delete-keychain")
                    .arg(&self.0)
                    .output();
            }
        }

        let path =
            std::env::temp_dir().join(format!("ats-4269-{}.keychain-db", uuid::Uuid::new_v4()));
        let guard = TestKeychain(path);
        assert!(Command::new("security")
            .args(["create-keychain", "-p", "test-only-password"])
            .arg(&guard.0)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("security")
            .args(["unlock-keychain", "-p", "test-only-password"])
            .arg(&guard.0)
            .status()
            .unwrap()
            .success());

        let token = crate::models::TokenData::new(
            "ya29.test-access".to_string(),
            "1//test-refresh".to_string(),
            3600,
            Some("new@example.com".to_string()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(
            crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.into(),
        ));
        let account =
            crate::models::Account::new("acc-2".to_string(), "new@example.com".to_string(), token);

        let absent = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity-unified",
                "-w",
            ])
            .arg(&guard.0)
            .output()
            .unwrap();
        assert_eq!(absent.status.code(), Some(44));
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join(".gemini/antigravity-unified-session");
        sync_unified_session(&marker, Some(true), || {
            sync_unified_app_keyring_in(&account, Some(&guard.0))
        })
        .unwrap();
        assert!(marker.is_file());
        let initial = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity-unified",
                "-w",
            ])
            .arg(&guard.0)
            .output()
            .unwrap();
        assert!(initial.status.success());
        assert!(initial.stdout.starts_with(b"go-keyring-base64:"));

        let fixture = STANDARD.encode(
            r#"{"token":{"access_token":"old","refresh_token":"old"},"unified":true,"writer_id":"client"}"#,
        );
        // Update only the synthetic payload. Changing this item's ACL would
        // prompt the user and is unrelated to credential synchronization.
        let mut seed = Command::new("security");
        seed.args([
            "add-generic-password",
            "-U",
            "-s",
            "gemini",
            "-a",
            "antigravity-unified",
            "-w",
            &format!("go-keyring-base64:{}", fixture),
        ])
        .arg(&guard.0);
        assert!(credential_command_output(seed, None)
            .unwrap()
            .status
            .success());

        sync_unified_app_keyring_in(&account, Some(&guard.0))
            .expect("isolated keychain unified sync should succeed");

        let output = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity-unified",
                "-w",
            ])
            .arg(&guard.0)
            .output()
            .unwrap();
        assert!(output.status.success());
        let raw = String::from_utf8(output.stdout).unwrap();
        let decoded = String::from_utf8(
            STANDARD
                .decode(raw.trim().strip_prefix("go-keyring-base64:").unwrap())
                .unwrap(),
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
        assert_eq!(parsed["token"]["refresh_token"], "1//test-refresh");
        assert_eq!(parsed["id_token_email"], "new@example.com");
        assert_eq!(parsed["unified"], true);
        assert_eq!(parsed["writer_id"], "client");

        // Verify `delete_unified_app_keyring_in` removes the item cleanly and is idempotent.
        delete_unified_app_keyring_in(Some(&guard.0)).expect("delete should succeed");
        delete_unified_app_keyring_in(Some(&guard.0)).expect("second delete should be idempotent");
        let after_del = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity-unified",
                "-w",
            ])
            .arg(&guard.0)
            .output()
            .unwrap();
        assert_eq!(after_del.status.code(), Some(44));
    }
    #[test]
    fn unified_linux_targets_login_collection_with_safe_fallback() {
        let login = unified_linux_args::LOGIN_COLLECTION;
        let store_login = unified_linux_args::store_args(Some(login));
        assert!(store_login.contains(&format!("--collection={login}")));
        assert!(store_login.contains(&"antigravity-unified".to_string()));
        assert!(store_login.contains(&"store".to_string()));

        let store_default = unified_linux_args::store_args(None);
        assert!(!store_default.iter().any(|a| a.starts_with("--collection=")));

        let lookup = unified_linux_args::lookup_args();
        assert_eq!(
            lookup,
            vec![
                "lookup",
                "service",
                "gemini",
                "username",
                "antigravity-unified"
            ]
        );
        assert!(!lookup.iter().any(|a| a.starts_with("--collection")));

        // Store writes both login and default; warn only if login failed while default succeeded.
        let mut writes = Vec::new();
        let warn = unified_linux_args::store_with_fallback("tok", |col, _| {
            writes.push(col.map(str::to_string));
            if col.is_some() {
                Err("no login collection".to_string())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(warn.as_deref(), Some("no login collection"));
        assert_eq!(writes, vec![Some(login.to_string()), None]);

        let both_fail = unified_linux_args::store_with_fallback("tok", |col, _| {
            Err(if col.is_some() {
                "login fail"
            } else {
                "default fail"
            }
            .to_string())
        })
        .unwrap_err();
        assert_eq!(both_fail, "login fail");
    }

    #[test]
    fn file_credentials_set_unified_flag_only_for_unified_client() {
        let dir = tempfile::tempdir().unwrap();

        let unified_token = crate::models::TokenData::new(
            "acc-unified".into(),
            "ref-unified".into(),
            3600,
            Some("u@example.com".into()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(
            crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.into(),
        ));
        let unified_account =
            crate::models::Account::new("u-id".into(), "u@example.com".into(), unified_token);
        write_to_file_credentials_to_dir(
            dir.path(),
            &unified_account,
            FileCredentialTarget::AgyCli,
        )
        .unwrap();
        let unified_raw =
            std::fs::read_to_string(dir.path().join("jetski-standalone-oauth-token")).unwrap();
        let unified_json: serde_json::Value = serde_json::from_str(&unified_raw).unwrap();
        assert_eq!(
            unified_json.get("unified").and_then(|v| v.as_bool()),
            Some(true)
        );

        let legacy_token = crate::models::TokenData::new(
            "acc-legacy".into(),
            "ref-legacy".into(),
            3600,
            Some("l@example.com".into()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some("antigravity_desktop".into()));
        let legacy_account =
            crate::models::Account::new("l-id".into(), "l@example.com".into(), legacy_token);
        write_to_file_credentials_to_dir(dir.path(), &legacy_account, FileCredentialTarget::AgyCli)
            .unwrap();
        let legacy_raw =
            std::fs::read_to_string(dir.path().join("jetski-standalone-oauth-token")).unwrap();
        let legacy_json: serde_json::Value = serde_json::from_str(&legacy_raw).unwrap();
        assert!(legacy_json.get("unified").is_none());
    }

    #[test]
    fn marker_driven_reads_and_payload_client_key_detection() {
        assert_eq!(
            active_keyring_slot(true),
            (
                crate::modules::credential_contract::UNIFIED_KEYRING_ACCOUNT,
                crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY
            )
        );
        assert_eq!(
            active_keyring_slot(false),
            (
                crate::modules::credential_contract::LEGACY_KEYRING_ACCOUNT,
                "antigravity"
            )
        );

        let clear = unified_linux_args::clear_args();
        assert_eq!(
            clear,
            vec![
                "clear",
                "service",
                "gemini",
                "username",
                "antigravity-unified"
            ]
        );
        assert!(!clear.iter().any(|a| a.starts_with("--collection")));

        let unified_payload = r#"{"token":{"refresh_token":"rt-u"},"unified":true}"#;
        let parsed_unified =
            parse_keyring_payload_with_default_key(unified_payload, Some("antigravity")).unwrap();
        assert_eq!(parsed_unified.refresh_token, "rt-u");
        assert_eq!(
            parsed_unified.oauth_client_key.as_deref(),
            Some(crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY)
        );

        let plain_payload = r#"{"token":{"refresh_token":"rt-l"}}"#;
        let parsed_legacy =
            parse_keyring_payload_with_default_key(plain_payload, Some("antigravity")).unwrap();
        assert_eq!(parsed_legacy.refresh_token, "rt-l");
        assert_eq!(
            parsed_legacy.oauth_client_key.as_deref(),
            Some("antigravity")
        );

        let parsed_no_default =
            parse_keyring_payload_with_default_key(plain_payload, None).unwrap();
        assert_eq!(parsed_no_default.oauth_client_key, None);

        let dir = tempfile::tempdir().unwrap();
        let gemini = dir.path().join(".gemini");
        std::fs::create_dir_all(gemini.join("antigravity-cli")).unwrap();
        std::fs::write(
            gemini.join(crate::modules::credential_contract::UNIFIED_STANDALONE_TOKEN_FILE),
            r#"{"token":{"refresh_token":"rt-slot1"}}"#,
        )
        .unwrap();
        std::fs::write(
            gemini.join(crate::modules::credential_contract::STANDALONE_TOKEN_FILE),
            r#"{"token":{"refresh_token":"rt-slot0"}}"#,
        )
        .unwrap();
        std::fs::write(
            gemini
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
            r#"{"token":{"refresh_token":"rt-cli"}}"#,
        )
        .unwrap();

        let slot1 = read_from_file_credentials_from_dir_for_slot(&gemini, true).unwrap();
        assert_eq!(slot1.refresh_token, "rt-slot1");
        assert_eq!(
            slot1.oauth_client_key.as_deref(),
            Some(crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY)
        );

        std::fs::remove_file(
            gemini
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
        )
        .unwrap();
        let slot0 = read_from_file_credentials_from_dir_for_slot(&gemini, false).unwrap();
        assert_eq!(slot0.refresh_token, "rt-slot0");
        assert_eq!(slot0.oauth_client_key.as_deref(), Some("antigravity"));
    }
}
