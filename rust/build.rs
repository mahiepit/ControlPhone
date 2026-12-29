fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "ControlPhone");
        res.set("FileDescription", "ControlPhone 3 — Multi-phone Android Control Center (Rust / Direct3D 12)");
        res.set("LegalCopyright", "MIT © Thảo Gia");
        res.set("FileVersion", "3.0.0.0");
        res.set("ProductVersion", "3.0.0");
        // PerMonitorV2 High-DPI manifest so text & phone screens stay razor-sharp on 125%/150%/200% Windows scaling
        res.set_manifest(
            r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#,
        );
        let _ = res.compile();
    }
}
