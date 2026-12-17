//! OS deep-link handler registration manifests for `linkpoint://join` across
//! Linux, macOS, Windows, and Android.

use crate::invite::{DEEP_LINK_HOST, DEEP_LINK_SCHEME};

/// Generates a Linux XDG `.desktop` entry registering `linkpoint://` deep links.
pub fn linux_desktop_entry(exec_path: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Name=Linkpoint Worlds\n\
         Comment=Explore and host peer-to-peer worlds\n\
         Exec={exec_path} --deep-link %u\n\
         Terminal=false\n\
         Type=Application\n\
         Categories=Game;Network;\n\
         MimeType=x-scheme-handler/{DEEP_LINK_SCHEME};\n"
    )
}

/// Generates a macOS `Info.plist` `CFBundleURLTypes` snippet for `linkpoint://`.
pub fn macos_info_plist_url_types() -> String {
    format!(
        "<key>CFBundleURLTypes</key>\n\
         <array>\n\
           <dict>\n\
             <key>CFBundleURLName</key>\n\
             <string>org.linkpoint.worlds.invite</string>\n\
             <key>CFBundleURLSchemes</key>\n\
             <array>\n\
               <string>{DEEP_LINK_SCHEME}</string>\n\
             </array>\n\
           </dict>\n\
         </array>\n"
    )
}

/// Generates a Windows per-user `.reg` file registering `linkpoint://` URI handling.
pub fn windows_registry_snippet(exe_path: &str) -> String {
    let escaped = exe_path.replace('\\', "\\\\");
    format!(
        "Windows Registry Editor Version 5.00\r\n\r\n\
         [HKEY_CURRENT_USER\\Software\\Classes\\{DEEP_LINK_SCHEME}]\r\n\
         @=\"URL:Linkpoint Worlds Invite\"\r\n\
         \"URL Protocol\"=\"\"\r\n\r\n\
         [HKEY_CURRENT_USER\\Software\\Classes\\{DEEP_LINK_SCHEME}\\shell\\open\\command]\r\n\
         @=\"\\\"{escaped}\\\" --deep-link \\\"%1\\\"\"\r\n"
    )
}

/// Generates an Android `AndroidManifest.xml` intent filter for `linkpoint://join`.
pub fn android_manifest_intent_filter() -> String {
    format!(
        "<intent-filter>\n\
           <action android:name=\"android.intent.action.VIEW\" />\n\
           <category android:name=\"android.intent.category.DEFAULT\" />\n\
           <category android:name=\"android.intent.category.BROWSABLE\" />\n\
           <data android:scheme=\"{DEEP_LINK_SCHEME}\" android:host=\"{DEEP_LINK_HOST}\" />\n\
         </intent-filter>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_registration_manifests_contain_linkpoint_scheme() {
        assert!(
            linux_desktop_entry("/usr/bin/linkpoint-worlds").contains("x-scheme-handler/linkpoint")
        );
        assert!(macos_info_plist_url_types().contains("<string>linkpoint</string>"));
        assert!(
            windows_registry_snippet("C:\\Program Files\\Linkpoint\\worlds.exe")
                .contains("Software\\Classes\\linkpoint")
        );
        assert!(android_manifest_intent_filter()
            .contains("android:scheme=\"linkpoint\" android:host=\"join\""));
    }
}
