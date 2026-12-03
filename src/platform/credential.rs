//! Windows 凭据管理器（Credential Manager）API Key 安全存取封装
//!
//! 实现流程：
//! 1. 将在线翻译 API Key 等敏感凭据写入 Windows 系统加密凭据库（`CRED_TYPE_GENERIC` + `CRED_PERSIST_LOCAL_MACHINE`）；
//! 2. 读取时直接从系统凭据库提取并由 `CredFree` 安全释放系统缓冲；
//! 3. 绝不将明文密钥写入 `config.toml`、云盘同步目录或日志文件。

use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{HSTRING, PWSTR, w};

use crate::error::{ZephError, ZephResult};

const TARGET_TRANSLATE_KEY: &str = "ZephBar/TranslateApiKey";
/// Windows Generic Credential Blob 最大字节上限（CRED_MAX_CREDENTIAL_BLOB_SIZE = 5 * 512）
const MAX_CREDENTIAL_BLOB_BYTES: usize = 2560;

/// 保存或清空在线翻译 API Key（传入空串等同删除）
pub fn save_translate_api_key(secret: &str) -> ZephResult<()> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return delete_translate_api_key();
    }
    if trimmed.len() > MAX_CREDENTIAL_BLOB_BYTES {
        return Err(ZephError::Init(
            "密钥长度超出系统凭据管理器上限（2560 字节）".to_string(),
        ));
    }

    let target = HSTRING::from(TARGET_TRANSLATE_KEY);
    let mut bytes = trimmed.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_ptr().cast_mut()),
        CredentialBlobSize: bytes.len() as u32,
        CredentialBlob: bytes.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(w!("ZephBar").as_ptr().cast_mut()),
        ..Default::default()
    };

    // SAFETY: target 与 bytes 在 CredWriteW 调用同步返回期间全程存活且有效。
    let write_res = unsafe { CredWriteW(&cred, 0) };
    // 写入完成后立即擦除临时堆缓冲中的明文密钥字节
    for b in &mut bytes {
        // SAFETY: b 为有效独占可变 u8 引用，volatile 写入防止编译器死存储消除优化。
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    write_res.map_err(|e| ZephError::Init(format!("保存凭据失败: {e}")))?;
    Ok(())
}

/// 从 Windows 凭据管理器读取翻译 API Key（不存在时返回 `None`）
pub fn load_translate_api_key() -> Option<String> {
    let target = HSTRING::from(TARGET_TRANSLATE_KEY);
    let mut cred_ptr: *mut CREDENTIALW = core::ptr::null_mut();

    // SAFETY: CredReadW 成功后通过 CredFree 成对释放系统分配的 CREDENTIALW 内存块。
    unsafe {
        if CredReadW(&target, CRED_TYPE_GENERIC, None, &raw mut cred_ptr).is_err()
            || cred_ptr.is_null()
        {
            return None;
        }
        let cred = &*cred_ptr;
        let result = if !cred.CredentialBlob.is_null() && cred.CredentialBlobSize > 0 {
            let slice =
                core::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            Some(String::from_utf8_lossy(slice).into_owned())
        } else {
            None
        };
        CredFree(cred_ptr.cast());
        result
    }
}

/// 删除已保存的翻译 API Key
pub fn delete_translate_api_key() -> ZephResult<()> {
    let target = HSTRING::from(TARGET_TRANSLATE_KEY);
    // SAFETY: target 为合法空结尾宽字符串；不存在时忽略错误。
    unsafe {
        let _ = CredDeleteW(&target, CRED_TYPE_GENERIC, None);
    }
    Ok(())
}
