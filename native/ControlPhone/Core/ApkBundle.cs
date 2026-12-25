using System.IO;
using System.IO.Compression;

namespace ControlPhone.Core;

/// <summary>
/// Gói cài đặt nhiều phần: .apks (SAI), .xapk (APKPure), .apkm (APKMirror) — thực chất là tệp zip gồm APK chính + các phần tách
/// (theo CPU, ngôn ngữ, mật độ màn hình), đôi khi kèm dữ liệu OBB. "adb install" chỉ nhận .apk nên phải giải nén rồi dùng
/// "adb install-multiple". Giải nén 1 lần, dùng cho mọi máy; xoá thư mục tạm khi cài xong (<see cref="Dispose"/>).
/// </summary>
public sealed class ApkBundle : IDisposable
{
    public List<string> Apks { get; } = [];
    /// <summary>Tệp OBB: (tệp trên PC, đường dẫn trên điện thoại).</summary>
    public List<(string Local, string Remote)> Obbs { get; } = [];
    readonly string dir;

    ApkBundle(string dir) => this.dir = dir;

    static bool Ext(string file, params string[] exts) => exts.Contains(Path.GetExtension(file), StringComparer.OrdinalIgnoreCase);
    public static bool IsBundle(string file) => Ext(file, ".apks", ".xapk", ".apkm");
    /// <summary>Tệp cài đặt được (kéo thả vào cửa sổ → cài, không phải gửi như tệp thường).</summary>
    public static bool IsInstallable(string file) => Ext(file, ".apk") || IsBundle(file);

    public static ApkBundle Extract(string file)
    {
        var b = new ApkBundle(Path.Combine(Path.GetTempPath(), "ControlPhone-apk", Guid.NewGuid().ToString("N")));
        try
        {
            Directory.CreateDirectory(b.dir);
            using var zip = ZipFile.OpenRead(file);
            var apks = zip.Entries.Where(e => Ext(e.Name, ".apk")).ToList();
            // .apks do bundletool tạo: chứa nhiều bộ cho nhiều loại máy, phải chọn theo từng máy — chỉ dùng được bản universal
            if (zip.GetEntry("toc.pb") != null)
                apks = apks.Where(e => e.Name.Equals("universal.apk", StringComparison.OrdinalIgnoreCase)).Take(1).ToList();
            if (apks.Count == 0) throw new InvalidDataException("Gói này không có APK cài được cho mọi máy (hãy dùng bản .apk, .xapk hoặc .apks xuất từ SAI)");
            int n = 0;
            foreach (var e in apks)
            {
                // tự đặt tên tệp (không dùng đường dẫn trong zip: "..\" có thể ghi ra ngoài thư mục tạm)
                var local = Path.Combine(b.dir, $"{n++:00}_{Actions.SafeName(Path.GetFileNameWithoutExtension(e.Name))}.apk");
                e.ExtractToFile(local);
                b.Apks.Add(local);
            }
            foreach (var e in zip.Entries.Where(e => Ext(e.Name, ".obb")))
            {
                // Android/obb/<gói>/<tệp>.obb
                var parts = e.FullName.Replace('\\', '/').Split('/');
                var pkg = parts.Length >= 2 ? parts[^2] : "";
                if (!System.Text.RegularExpressions.Regex.IsMatch(pkg, @"^[A-Za-z]\w*(\.\w+)+$") || !System.Text.RegularExpressions.Regex.IsMatch(e.Name, @"^[\w.\-]+$")) continue;
                var local = Path.Combine(b.dir, $"{n++:00}.obb");
                e.ExtractToFile(local);
                b.Obbs.Add((local, $"/sdcard/Android/obb/{pkg}/{e.Name}"));
            }
            return b;
        }
        catch { b.Dispose(); throw; }
    }

    public void Dispose() { try { if (Directory.Exists(dir)) Directory.Delete(dir, recursive: true); } catch { /* thư mục tạm */ } }
}
