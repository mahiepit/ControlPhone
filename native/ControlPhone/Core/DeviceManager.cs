using System.Collections.ObjectModel;
using System.IO;
using System.Text.RegularExpressions;
using System.Windows.Threading;
using ControlPhone.Adb;
using ControlPhone.Scrcpy;
using ControlPhone.Video;

namespace ControlPhone.Core;

/// <summary>
/// Quản lý thiết bị (chuyển từ server/devices.js). Mọi trạng thái được xử lý trên luồng giao diện
/// (các lệnh adb chạy bất đồng bộ); gói video đi thẳng từ luồng đọc của từng máy vào bộ giải mã.
/// </summary>
public sealed class DeviceManager : IDisposable
{
    readonly Dispatcher ui;
    readonly CancellationTokenSource cts = new();
    readonly Dictionary<string, string> serialToId = [];      // addr → hwId
    readonly Dictionary<string, string> serialStates = [];    // addr → state
    // máy đã kiểm tra khoá uỷ quyền / thời hạn uỷ quyền trong lần chạy này
    readonly System.Collections.Concurrent.ConcurrentDictionary<string, byte> keyChecked = new();
    readonly HashSet<string> probing = [];
    readonly Dictionary<string, string> probeErrors = [];
    readonly SemaphoreSlim probeLimiter = new(8), infoLimiter = new(8);
    SemaphoreSlim startLimiter;
    const int SlotMs = 8000; // máy bình thường xong trong 1–3 giây; lâu hơn thì không giữ chỗ của máy khác nữa (xem Slot)
    IReadOnlyList<AdbDevice> lastTrack = [];
    DispatcherTimer? infoTimer, wifiTimer;
    bool stopping;

    public ObservableCollection<PhoneDevice> Devices { get; } = new();
    readonly Dictionary<string, PhoneDevice> byId = [];
    public event Action<string, bool>? Log;               // (thông báo, là lỗi)
    public event Action<PhoneDevice, string>? Clipboard;   // điện thoại gửi clipboard
    public event Action? ListChanged;

    public DeviceManager(Dispatcher ui)
    {
        this.ui = ui;
        startLimiter = new SemaphoreSlim(Math.Max(1, Store.Settings.MaxParallelStart));
    }

    public PhoneDevice? Get(string id) => byId.GetValueOrDefault(id);
    public PhoneDevice? ByVid(int vid) => byId.Values.FirstOrDefault(d => d.Vid == vid);
    public string LabelOf(PhoneDevice d) => $"#{d.Num} {(d.Label != "" ? d.Label : d.Model != "" ? d.Model : d.Id)}";

    public void Start()
    {
        // danh sách "serial bị trùng" của bản ≤ 2.0.7 không còn dùng (định danh giờ là serial USB)
        if (Store.State.DupSerials.Count > 0) { Store.State.DupSerials.Clear(); Store.Save(); }
        _ = Task.Run(async () =>
        {
            await AdbClient.StartServerAsync();
            await AdbClient.TrackDevicesAsync(list => ui.BeginInvoke(() => OnTrack(list)), e => ui.BeginInvoke(() => Log?.Invoke("adb: " + e, true)), cts.Token);
        });
        infoTimer = new DispatcherTimer(TimeSpan.FromSeconds(20), DispatcherPriority.Background, (_, _) => { RefreshAllInfo(); HealUnauthorized(); DropDeadNetTransports(); }, ui);
        wifiTimer = new DispatcherTimer(TimeSpan.FromSeconds(20), DispatcherPriority.Background, (_, _) => { _ = AutoReconnectWifiAsync(); _ = LanDiscoverAsync(); }, ui);
        if (Store.Settings.LanAuto) _ = Task.Delay(4000).ContinueWith(_ => ui.BeginInvoke(() => _ = LanDiscoverAsync()), TaskScheduler.Default);
        infoTimer.Start(); wifiTimer.Start();
    }

    void Add(PhoneDevice d) { byId[d.Id] = d; Devices.Add(d); ListChanged?.Invoke(); }
    void Remove(PhoneDevice d) { if (byId.TryGetValue(d.Id, out var x) && x == d) byId.Remove(d.Id); Devices.Remove(d); ListChanged?.Invoke(); }
    void Changed(PhoneDevice d) { d.Changed(); ListChanged?.Invoke(); }

    // ---------- theo dõi adb ----------
    /// <summary>
    /// Chế độ "Chỉ hiển thị 1 điện thoại": serial USB / địa chỉ của máy được chọn. Khác null thì mọi máy khác bị bỏ qua hoàn
    /// toàn (không đọc thông tin, không mở luồng) — chỉ tập trung 1 máy.
    /// </summary>
    public static string? SingleAddr { get; set; }

    static bool IsSingleTarget(string addr) =>
        SingleAddr == null || addr == SingleAddr || AdbClient.SplitAddr(addr).Serial == AdbClient.SplitAddr(SingleAddr).Serial;

    void OnTrack(IReadOnlyList<AdbDevice> list)
    {
        using var _op = StallWatch.Op("adb: danh sách máy thay đổi");
        if (stopping) return;
        if (SingleAddr != null) list = list.Where(x => IsSingleTarget(x.Addr)).ToList();
        if (AddrFilter is { } only) list = list.Where(x => only(x.Addr)).ToList();
        // kết nối xwdb tạm thời của bước tự cấp quyền: không nhận thành máy/đường kết nối
        if (!healing.IsEmpty) list = list.Where(x => !healing.ContainsKey(x.Addr)).ToList();
        lastTrack = list;
        var seen = list.ToDictionary(x => x.Addr, x => x.State);
        // serial biến mất hoặc không còn ở trạng thái device
        foreach (var (addr, id) in serialToId.ToList())
        {
            if (seen.GetValueOrDefault(addr) == "device") continue;
            serialToId.Remove(addr);
            ScrcpySession.ForgetPushed(addr);
            if (byId.TryGetValue(id, out var d)) Detach(d, addr);
        }
        // máy đã rời recovery (khởi động lại vào Android / rút cáp)
        foreach (var addr in recoveryAddrs.Keys.ToList())
            if (seen.GetValueOrDefault(addr) != "recovery") DetachRecovery(addr);
        // ô thông báo (pending) không còn đúng trạng thái
        foreach (var d in byId.Values.Where(x => x.Pending).ToList())
        {
            var st = seen.GetValueOrDefault(d.ActiveAddr ?? "");
            bool probeErrorValid = d.Status == "error" && st == "device";
            if (!probeErrorValid && st != d.Status) { d.RestartCts?.Cancel(); Remove(d); }
        }
        // kết nối qua mạng bị "offline" (máy rời mạng / box gạt về USB): adb giữ mãi mục này. Không hiện ô lỗi cho nó (ô thật của
        // máy đã báo mất kết nối), và ngắt hẳn nếu quá 30 giây (xem DropDeadNetTransports) — tự nối lại khi máy có mạng lại.
        long nowMs = Environment.TickCount64;
        foreach (var k in netOfflineSince.Keys.ToList()) if (seen.GetValueOrDefault(k) != "offline") netOfflineSince.Remove(k);
        foreach (var x in list.Where(x => x.State == "offline" && AdbClient.IsWifiSerial(x.Addr))) netOfflineSince.TryAdd(x.Addr, nowMs);
        foreach (var x in list)
        {
            if (x.State == "offline" && AdbClient.IsWifiSerial(x.Addr)) continue;
            if (x.State == "device")
            {
                if (!serialToId.ContainsKey(x.Addr) && !probing.Contains(x.Addr)) _ = ProbeAsync(x.Addr);
            }
            else if (x.State == "recovery") AttachRecovery(x.Addr); // TWRP...: hiện màn hình recovery + điều khiển
            else
            {
                var pid = "pending:" + x.Addr;
                if (!byId.TryGetValue(pid, out var d))
                {
                    d = new PhoneDevice(pid) { Pending = true, ActiveAddr = x.Addr, Model = x.Addr };
                    d.Transports[x.Addr] = AdbClient.IsWifiSerial(x.Addr) ? "wifi" : "usb";
                    Add(d);
                }
                d.Status = x.State;
                d.Error = x.State == "unauthorized" ? "Hãy bấm \"Cho phép gỡ lỗi USB\" trên điện thoại" : "Thiết bị đang " + x.State;
                if (x.State == "unauthorized" && TryHealViaXwdb(x.Addr)) d.Error = "Đang tự cấp lại quyền ADB qua xwdb…";
                Changed(d);
            }
        }
        foreach (var k in serialStates.Keys.ToList()) if (!seen.ContainsKey(k)) serialStates.Remove(k);
        foreach (var (k, v) in seen) serialStates[k] = v;
    }

    // ---------- OTG / LAN ----------
    /// <summary>Chỉ dùng khi kiểm thử: giới hạn các địa chỉ adb được nhận / được tự kết nối.</summary>
    public static Func<string, bool>? AddrFilter;

    public static int[] ParsePorts(string s)
    {
        var ports = s.Split([',', ' ', ';'], StringSplitOptions.RemoveEmptyEntries)
            .Select(p => int.TryParse(p, out var v) && v is > 0 and < 65536 ? v : 0).Where(v => v != 0).Distinct().ToArray();
        return ports.Length > 0 ? ports : [5555];
    }

    /// <summary>1 máy mở nhiều cổng (vd. 5555 và 15555): chỉ nối cổng đứng trước trong danh sách cài đặt.</summary>
    public static List<string> PickLanTargets(IEnumerable<(string Ip, int Port)> open, int[] ports) =>
        open.GroupBy(o => o.Ip).Select(g => g.OrderBy(o => Array.IndexOf(ports, o.Port)).First()).Select(o => $"{o.Ip}:{o.Port}").ToList();

    /// <summary>Các (IP, cổng) trong mạng LAN của PC đang mở một trong các cổng, trừ IP cần bỏ qua.</summary>
    static async Task<List<(string Ip, int Port)>> ScanLanAsync(int[] ports, HashSet<string> skipIps, CancellationToken ct = default)
    {
        var hosts = Actions.LocalHosts().Where(h => !skipIps.Contains(h)).ToList();
        var open = new System.Collections.Concurrent.ConcurrentBag<(string, int)>();
        using var lim = new SemaphoreSlim(128);
        await Task.WhenAll(hosts.SelectMany(h => ports.Select(port => (h, port))).Select(async x =>
        {
            if (ct.IsCancellationRequested) return;
            try { await lim.WaitAsync(ct).ConfigureAwait(false); }
            catch (OperationCanceledException) { return; }
            try
            {
                if (ct.IsCancellationRequested) return;
                using var c = new System.Net.Sockets.TcpClient();
                using var t = CancellationTokenSource.CreateLinkedTokenSource(ct);
                t.CancelAfter(500);
                await c.ConnectAsync(x.h, x.port, t.Token).ConfigureAwait(false);
                open.Add((x.h, x.port));
            }
            catch { }
            finally { lim.Release(); }
        })).ConfigureAwait(false);
        return [.. open];
    }

    bool lanBusy;

    /// <summary>
    /// Chế độ OTG/LAN: box chuyển điện thoại sang cổng mạng dây (OTG) thì không còn USB tới PC — máy chỉ còn adb qua mạng.
    /// Quét mạng LAN của PC (20 giây/lần) tìm máy đang mở cổng adb và tự kết nối: cắm máy vào box là máy tự hiện, không phải
    /// nhập IP hay bấm quét. Bỏ qua IP của máy đang có đường USB (1 máy không cần 2 đường, và chương trình khác dùng chung adb
    /// server sẽ thấy mỗi máy 2 lần). Máy được nhận đúng ô cũ nhờ serial USB thật (xem ResolveId).
    /// </summary>
    async Task LanDiscoverAsync()
    {
        if (!Store.Settings.LanAuto || stopping || SingleAddr != null || lanBusy) return;
        lanBusy = true;
        try
        {
            var ports = ParsePorts(Store.Settings.LanPorts);
            var skip = byId.Values.Where(d => d.HasUsb && d.Ip != "").Select(d => d.Ip).ToHashSet();
            foreach (var a in serialStates.Keys.Where(AdbClient.IsWifiSerial)) skip.Add(a.Split(':')[0]); // IP đã có kết nối
            var open = await ScanLanAsync(ports, skip, cts.Token);
            if (stopping || cts.IsCancellationRequested) return;
            long now = Environment.TickCount64;
            // lịch thử thưa riêng của bước quét: cổng vừa quét thấy mở thì adbd đang nghe — không bị chặn bởi những lần
            // "nối lại theo IP cũ" thất bại lúc box đang chuyển chế độ (máy chưa có mạng, có thể đã giãn tới 10 phút)
            var targets = PickLanTargets(open, ports).Where(a => (AddrFilter?.Invoke(a) ?? true) && !healing.ContainsKey(a)
                && !(lanBackoff.TryGetValue(a, out var b) && now < b.NextAt)).ToList();
            using var lim = new SemaphoreSlim(4);
            await Task.WhenAll(targets.Select(async t =>
            {
                if (stopping || cts.IsCancellationRequested) return;
                try { await lim.WaitAsync(cts.Token); }
                catch (OperationCanceledException) { return; }
                try
                {
                    if (stopping || cts.IsCancellationRequested) return;
                    var r = await AdbClient.RunAsync(["connect", t], 8000, cts.Token);
                    if (stopping || cts.IsCancellationRequested) return;
                    bool ok = r.Out.Contains("connected to", StringComparison.OrdinalIgnoreCase) && !r.Out.Contains("unable", StringComparison.OrdinalIgnoreCase);
                    await ui.InvokeAsync(() =>
                    {
                        if (ok) { lanBackoff.Remove(t); wifiBackoff.Remove(t); return; }
                        int fails = lanBackoff.TryGetValue(t, out var old) ? old.Fails + 1 : 1;
                        lanBackoff[t] = (fails, Environment.TickCount64 + Math.Min(20_000L << Math.Min(fails, 3), 120_000));
                    });
                }
                finally { lim.Release(); }
            }));
        }
        catch { /* chỉ là tìm thêm máy */ }
        finally { lanBusy = false; }
    }

    /// <summary>
    /// Bật adb qua mạng trên máy đang cắm USB, để khi box chuyển sang OTG (cổng mạng dây, không còn USB tới PC) vẫn điều
    /// khiển được. Máy root: cấy khoá PC trước (khỏi bị hỏi uỷ quyền qua mạng) rồi đặt cổng cố định — giữ cả sau khi khởi động
    /// lại; adbd khởi động lại 1 lần (USB rớt ~2 giây). Máy không root: adb tcpip, mất khi máy khởi động lại.
    /// </summary>
    public async Task<(bool Ok, string Msg)> PrepareLanAsync(PhoneDevice d, string addr)
    {
        int port = ParsePorts(Store.Settings.LanPorts)[0];
        if (AdbClient.IsWifiSerial(addr)) return (true, "Máy đang kết nối qua mạng sẵn rồi");
        string st;
        try { st = await AdbClient.ShellAsync(addr, "echo \"P=$(getprop service.adb.tcp.port)/$(getprop persist.adb.tcp.port)\"; ip -o -f inet addr show scope global 2>/dev/null | awk '{print \"IF=\" $2 \" \" $4}'", 10000); }
        catch (Exception e) { return (false, e.Message); }
        // IP để nhớ: chỉ cổng mạng dây (eth) hoặc WiFi (wlan), ưu tiên mạng dây. Bỏ tun0 (gnirehtet / VPN: 10.0.0.2, PC không
        // tới được), rmnet (di động)...
        var ip = Regex.Matches(st, @"IF=(\S+) (\d+\.\d+\.\d+\.\d+)").Select(m => (If: m.Groups[1].Value, Ip: m.Groups[2].Value))
            .Where(x => x.If.StartsWith("eth") || x.If.StartsWith("wlan")).OrderBy(x => x.If.StartsWith("eth") ? 0 : 1).Select(x => x.Ip).FirstOrDefault() ?? "";
        var cur = Regex.Match(st, @"P=(\d*)/(\d*)");
        // adbd nghe theo service.adb.tcp.port, trống thì theo persist.adb.tcp.port (ROM đặt sẵn cổng cố định)
        bool persistent = cur.Groups[2].Value == port.ToString();
        bool listening = cur.Groups[1].Value == port.ToString() || (cur.Groups[1].Value == "" && persistent);
        if (d.Root)
        {
            var k = await AdbClient.PersistAdbKeyAsync(addr);
            if (!k.Ok) return (false, "Chưa bật (tránh bị hỏi uỷ quyền qua mạng): " + k.Msg);
            if (listening && !persistent)
            {
                // đang nghe sẵn (adb tcpip trước đó): chỉ đặt cố định cho lần khởi động sau, KHÔNG khởi động lại adbd (USB không rớt)
                string o;
                try { o = await AdbClient.ShellAsync(addr, $"su -c 'setprop persist.adb.tcp.port {port}; echo SET' 2>&1", 15000); } catch (Exception e) { o = e.Message; }
                if (!o.Contains("SET")) return (false, o.Trim());
            }
            else if (!listening)
            {
                // đánh dấu trước: adbd khởi động lại làm USB rớt ~2 giây rồi máy được nhận lại → không làm lại lần nữa
                await ui.InvokeAsync(() => { Store.Meta(d.Id).LanReady = true; Store.Save(); });
                string o;
                try { o = await AdbClient.ShellAsync(addr, $"su -c 'setprop persist.adb.tcp.port {port}; setprop service.adb.tcp.port {port}; echo SET; setprop ctl.restart adbd' 2>&1", 20000); }
                catch (Exception e) { o = "SET " + e.Message; } // adbd khởi động lại cắt kết nối giữa chừng
                if (!o.Contains("SET")) return (false, o.Trim());
            }
        }
        else if (!listening)
        {
            var r = await AdbClient.RunAsync([.. AdbClient.Sel(addr), "tcpip", port.ToString()], 15000);
            if (r.Code != 0) return (false, r.Out);
        }
        await ui.InvokeAsync(() =>
        {
            var m = Store.Meta(d.Id);
            m.LanReady = true;
            // nhớ địa chỉ: khi máy mất USB (box sang OTG) sẽ được nối lại ngay qua địa chỉ này, không chờ quét
            if (ip != "") { m.Wifi = $"{ip}:{port}"; if (!Store.State.WifiHistory.Contains(m.Wifi)) Store.State.WifiHistory.Add(m.Wifi); }
            Store.Save();
        });
        return (true, (ip != "" ? I18n.T("Đã bật ADB qua mạng: {0}:{1}", ip, port) : I18n.T("Đã bật ADB qua mạng (cổng {0}) — máy chưa có IP", port))
            + " · " + I18n.T(d.Root ? "giữ sau khi khởi động lại" : "mất khi máy khởi động lại"));
    }

    // ---------- chuyển USB ↔ WiFi / LAN ----------
    /// <summary>Đặt đường kết nối riêng cho máy và đổi sang ngay nếu đường đó đang có (gọi trên luồng giao diện).</summary>
    public void SetPreferredTransport(PhoneDevice d, string type)
    {
        Store.Meta(d.Id).Prefer = type;
        Store.Save();
        ChooseTransport(d);
        Changed(d);
    }

    /// <summary>
    /// USB → WiFi / LAN: bật adb qua mạng (nếu máy chưa bật), nối qua IP của máy rồi CHUYỂN HẲN sang đường mạng, kể cả khi cáp USB
    /// vẫn cắm (trước đây còn cáp là máy ở lại USB vì cài đặt chung ưu tiên USB). Không nối được thì giữ nguyên USB.
    /// </summary>
    public async Task<(bool Ok, string Msg)> SwitchToWifiAsync(PhoneDevice d, string addr)
    {
        // Transports chỉ được đọc trên luồng giao diện (luồng nền đọc đúng lúc adb báo máy đổi là lỗi)
        string? NetAddr() => d.Transports.FirstOrDefault(t => t.Value == "wifi").Key;
        int seq = 0;
        var net = await ui.InvokeAsync(() => { seq = ++d.SwitchSeq; var a = NetAddr(); if (a != null) { RememberWifi(d.Id, a); SetPreferredTransport(d, "wifi"); } return a; });
        if (net != null) return (true, I18n.T("Đã chuyển sang WiFi / LAN: {0}", net));
        bool Replaced() => Volatile.Read(ref d.SwitchSeq) != seq;

        var st = await AdbClient.ShellAsync(addr, "echo \"P=$(getprop service.adb.tcp.port)/$(getprop persist.adb.tcp.port)\"; ip -o -f inet addr show scope global 2>/dev/null | awk '{print \"IF=\" $2 \" \" $4}'", 10000);
        // chỉ mạng dây (eth) hoặc WiFi (wlan) — xem PrepareLanAsync
        var ip = Regex.Matches(st, @"IF=(\S+) (\d+\.\d+\.\d+\.\d+)").Select(m => (If: m.Groups[1].Value, Ip: m.Groups[2].Value))
            .Where(x => x.If.StartsWith("eth") || x.If.StartsWith("wlan")).OrderBy(x => x.If.StartsWith("eth") ? 0 : 1).Select(x => x.Ip).FirstOrDefault() ?? "";
        if (ip == "") return (false, "Máy chưa kết nối WiFi / mạng LAN");
        var port = Regex.Match(st, @"P=(\d*)/(\d*)");
        bool listening = port.Groups[1].Value == "5555" || (port.Groups[1].Value == "" && port.Groups[2].Value == "5555");
        var target = ip + ":5555";
        // máy root: khoá phải có trong adb_keys trước, nếu không sẽ bị hỏi uỷ quyền lại khi nối qua mạng
        if (d.Root)
        {
            var k = await AdbClient.PersistAdbKeyAsync(addr);
            if (!k.Ok) return (false, "Chưa chuyển WiFi (tránh mất uỷ quyền): " + k.Msg);
        }
        if (Replaced()) return (false, SwitchReplaced);
        // adb tcpip khởi động lại adbd (USB rớt vài giây) → chỉ làm khi máy chưa mở cổng
        if (!listening)
        {
            await AdbClient.RunAsync([.. AdbClient.Sel(addr), "tcpip", "5555"], 15000);
            await Task.Delay(2500);
        }
        (int Code, string Out) r = (1, "");
        bool ok = false;
        for (int i = 0; i < 4 && !ok; i++)
        {
            if (i > 0) await Task.Delay(1500);
            if (Replaced()) return (false, SwitchReplaced);
            r = await AdbClient.RunAsync(["connect", target], 10000);
            ok = r.Out.Contains("connected to");
        }
        if (!ok)
        {
            var msg = r.Out;
            if (Regex.IsMatch(msg, "refused|10061")) msg += "\n→ ROM của máy này chặn ADB qua TCP (hay gặp ở Samsung Android 11+). Hãy bật \"Gỡ lỗi không dây\" trong Tuỳ chọn nhà phát triển rồi dùng \"Ghép nối mã\".";
            return (false, msg);
        }
        bool drop = false;
        await ui.InvokeAsync(() =>
        {
            if (Replaced()) { drop = Store.Meta(d.Id).Prefer == "usb"; return; } // đổi ý sang USB trong lúc đang nối
            RememberWifi(d.Id, target); SetPreferredTransport(d, "wifi");
        });
        if (drop)
        {
            await AdbClient.RunAsync(["disconnect", target], 8000);
            await ui.InvokeAsync(() => { var m = Store.Meta(d.Id); if (m.Prefer == "usb" && m.Wifi == target) { m.Wifi = null; Store.Save(); } });
        }
        // "connected" mới là nối được cổng: chờ máy được nhận và luồng thật sự đổi sang đường mạng rồi mới báo xong
        for (int i = 0; i < 30; i++)
        {
            if (Replaced()) return (false, SwitchReplaced);
            if (await ui.InvokeAsync(() => d.Transport == "wifi")) return (true, I18n.T("Đã chuyển sang WiFi / LAN: {0}", target));
            await Task.Delay(500);
        }
        return (false, I18n.T("Đã nối {0} nhưng máy chưa sẵn sàng qua mạng — sẽ tự chuyển khi nhận được", target));
    }

    const string SwitchReplaced = "Đã bỏ qua: máy này vừa nhận lệnh đổi kết nối khác";

    /// <summary>
    /// WiFi / LAN → USB. Đang cắm cáp: đổi sang USB trước rồi mới ngắt mạng (không lúc nào mất điều khiển). Chưa cắm cáp: GIỮ kết nối
    /// mạng, tự đổi sang USB ngay khi cắm cáp — trước đây ngắt luôn nên máy biến mất. KHÔNG khởi động lại adbd (máy chưa "Luôn cho
    /// phép" sẽ hỏi lại).
    /// </summary>
    public async Task<(bool Ok, string Msg)> SwitchToUsbAsync(PhoneDevice d, string addr)
    {
        int seq = 0;
        var (usb, nets) = await ui.InvokeAsync(() =>
        {
            seq = ++d.SwitchSeq;
            SetPreferredTransport(d, "usb");
            return (d.Transports.FirstOrDefault(t => t.Value == "usb").Key, d.Transports.Where(t => t.Value == "wifi").Select(t => t.Key).ToList());
        });
        if (usb == null) return (false, "Chưa cắm cáp USB: vẫn giữ kết nối mạng, sẽ tự chuyển sang USB ngay khi cắm cáp");
        bool Replaced() => Volatile.Read(ref d.SwitchSeq) != seq;
        await ui.InvokeAsync(() => { if (!Replaced()) { Store.Meta(d.Id).Wifi = null; Store.Save(); } }); // không tự nối lại qua mạng nữa
        if (nets.Count == 0) return (true, "Đang dùng USB");
        string wl = "";
        try { wl = await AdbClient.ShellAsync(usb, "settings get global adb_wifi_enabled 2>/dev/null", 8000); } catch { }
        if (Replaced()) return (false, SwitchReplaced); // vừa bấm chuyển sang WiFi: đừng ngắt đường mạng đang được chọn
        if (wl.Trim() == "1") { try { await AdbClient.ShellAsync(usb, "settings put global adb_wifi_enabled 0", 8000); } catch { } }
        foreach (var s in nets)
        {
            if (Replaced()) return (false, SwitchReplaced);
            await AdbClient.RunAsync(["disconnect", s.Split("@t")[0]], 8000);
        }
        return (true, "Đã chuyển về USB");
    }

    // ---------- recovery (TWRP...) ----------
    readonly Dictionary<string, string> recoveryAddrs = []; // addr → id của máy

    bool IsRecovery(PhoneDevice d) => d.ActiveAddr != null && recoveryAddrs.ContainsKey(d.ActiveAddr);

    /// <summary>
    /// adb báo máy ở trạng thái "recovery": vẫn là CHÍNH máy đó (cùng serial USB → cùng ô, cùng số thứ tự), nhưng không có
    /// Android nên không mở phiên scrcpy — hình và điều khiển đi qua <see cref="Recovery.RecoverySession"/>.
    /// </summary>
    void AttachRecovery(string addr)
    {
        if (recoveryAddrs.ContainsKey(addr)) return;
        bool wifi = AdbClient.IsWifiSerial(addr);
        var id = wifi ? Store.State.Devices.FirstOrDefault(kv => kv.Value.Wifi == addr).Key ?? "wifi:" + addr : AdbClient.SplitAddr(addr).Serial;
        if (byId.TryGetValue("pending:" + addr, out var pend)) Remove(pend);
        if (!byId.TryGetValue(id, out var d)) { d = new PhoneDevice(id); Add(d); }
        StopSessions(d);
        recoveryAddrs[addr] = id;
        d.Transports[addr] = wifi ? "wifi" : "usb";
        d.ActiveAddr = addr;
        StartRecovery(d, addr);
    }

    void StartRecovery(PhoneDevice d, string addr)
    {
        var r = new Recovery.RecoverySession(addr);
        d.Recovery = r;
        d.Status = "connecting"; d.Error = ""; d.HasFrame = false;
        Changed(d);
        r.InfoChanged += () => ui.BeginInvoke(() => { if (d.Recovery == r) { d.VideoW = r.ScreenW; d.VideoH = r.ScreenH; Changed(d); } });
        r.Ended += reason => ui.BeginInvoke(() => OnRecoveryEnded(d, r, reason));
        _ = Task.Run(async () =>
        {
            try
            {
                await r.StartAsync(cts.Token);
                await ui.InvokeAsync(() =>
                {
                    if (d.Recovery != r) return;
                    d.Status = "online"; d.Error = "";
                    d.Model = r.Device != "" ? $"{r.Name} · {r.Device}" : r.Name;
                    d.Android = ""; d.Battery = null;
                    Changed(d);
                });
            }
            catch (Exception e)
            {
                await ui.InvokeAsync(() => { if (d.Recovery == r) d.Error = e.Message; });
                r.Dispose();
            }
        });
    }

    void OnRecoveryEnded(PhoneDevice d, Recovery.RecoverySession r, string reason)
    {
        if (d.Recovery != r) return;
        d.Recovery = null;
        var addr = r.Addr;
        if (stopping || !recoveryAddrs.ContainsKey(addr)) return;
        // helper bị đóng nhưng máy vẫn ở recovery: báo trên ô rồi thử lại
        d.Status = "connecting";
        if (d.Error == "") d.Error = reason;
        d.HasFrame = false;
        Changed(d);
        _ = Task.Delay(4000).ContinueWith(_ => ui.BeginInvoke(() =>
        {
            if (!stopping && d.Recovery == null && recoveryAddrs.ContainsKey(addr) && d.ActiveAddr == addr) StartRecovery(d, addr);
        }), TaskScheduler.Default);
    }

    void DetachRecovery(string addr)
    {
        if (!recoveryAddrs.Remove(addr, out var id) || !byId.TryGetValue(id, out var d)) return;
        var r = d.Recovery;
        d.Recovery = null;
        r?.Dispose();
        d.Transports.Remove(addr);
        if (d.ActiveAddr == addr) d.ActiveAddr = null;
        d.HasFrame = false;
        ChooseTransport(d);
        Changed(d);
    }

    // ---------- tự cấp lại quyền ADB qua xwdb ----------
    readonly System.Collections.Concurrent.ConcurrentDictionary<string, byte> healing = new(); // địa chỉ xwdb đang dùng tạm
    readonly Dictionary<string, long> lastHeal = [];

    /// <summary>
    /// ADB USB của máy bị "chờ cho phép" (Android 11+ tự thu hồi khoá, hoặc adb_keys bị ghi đè) mà máy có xwdb của Xiaowei
    /// (adbd riêng chạy root, nghe 15555 qua WiFi, không phụ thuộc uỷ quyền USB): vào qua xwdb, cấy lại khoá PC + tắt thời hạn
    /// uỷ quyền, ngắt xwdb, rồi cho USB kết nối lại → máy tự về "device", không cần ai bấm "Cho phép". Không giữ kết nối
    /// WiFi thường trực (công cụ khác dùng chung adb server sẽ thấy mỗi máy 2 lần). Trả về true nếu đang/sắp thử.
    /// </summary>
    bool TryHealViaXwdb(string addr)
    {
        var serial = AdbClient.SplitAddr(addr).Serial;
        if (AdbClient.IsWifiSerial(addr)) return false;
        // máy mới (chưa từng được cấp quyền) → chưa biết IP của xwdb: tìm trong mạng LAN
        if (!Store.State.Devices.TryGetValue(serial, out var meta) || meta.Xwdb is not { } xw) return DiscoverXwdb();
        if (healing.ContainsKey(xw)) return true;
        long now = Environment.TickCount64;
        if (lastHeal.TryGetValue(serial, out var t) && now - t < 60_000) return false;
        lastHeal[serial] = now;
        healing[xw] = 0;
        var expectAid = meta.AndroidId;
        _ = Task.Run(async () =>
        {
            string result;
            try { result = await HealViaXwdbAsync(addr, xw, expectAid); }
            catch (Exception e) { result = e.Message; }
            finally { healing.TryRemove(xw, out _); }
            bool ok = result == "";
            ui.BeginInvoke(() => Log?.Invoke(ok ? I18n.T("Đã tự cấp lại quyền ADB cho {0} qua xwdb", serial) : I18n.T("Không tự cấp lại quyền ADB cho {0} qua xwdb: {1}", serial, result), !ok));
        });
        return true;
    }

    bool discovering;
    long lastDiscover = -120_000;

    readonly Dictionary<string, long> netOfflineSince = []; // kết nối qua mạng → lúc bắt đầu "offline"

    /// <summary>Ngắt các kết nối qua mạng đã "offline" quá 30 giây (gọi mỗi 20 giây).</summary>
    void DropDeadNetTransports()
    {
        long now = Environment.TickCount64;
        foreach (var (addr, since) in netOfflineSince.Where(kv => now - kv.Value > 30_000).ToList())
        {
            netOfflineSince.Remove(addr);
            _ = AdbClient.RunAsync(["disconnect", addr], 8000);
        }
    }

    /// <summary>Thử lại định kỳ cho máy USB vẫn "chờ cho phép" (danh sách adb không đổi thì OnTrack không chạy lại).</summary>
    void HealUnauthorized()
    {
        if (stopping) return;
        foreach (var addr in serialStates.Where(kv => kv.Value == "unauthorized").Select(kv => kv.Key).ToList()) TryHealViaXwdb(addr);
    }

    /// <summary>
    /// Tìm xwdb của các máy USB đang "chờ cho phép" mà chưa biết IP: quét cổng 15555 trong mạng LAN (bỏ qua IP đã biết),
    /// vào từng máy lạ, đọc serial USB (configfs của USB gadget — đúng cả với ROM nhân bản ro.serialno) rồi ghép với máy đang
    /// chờ. Tìm thấy → nhớ địa chỉ và tự cấp lại quyền. Tối đa 1 lần / 2 phút. Trả về true nếu đang tìm.
    /// </summary>
    bool DiscoverXwdb()
    {
        if (discovering) return true;
        long now = Environment.TickCount64;
        if (now - lastDiscover < 120_000) return false;
        var want = serialStates.Where(kv => kv.Value == "unauthorized" && !AdbClient.IsWifiSerial(kv.Key)).Select(kv => AdbClient.SplitAddr(kv.Key).Serial).ToHashSet();
        if (want.Count == 0) return false;
        discovering = true; lastDiscover = now;
        var known = Store.State.Devices.Values.Select(m => m.Xwdb?.Split(':')[0]).Concat(byId.Values.Select(d => d.Ip))
            .Where(ip => !string.IsNullOrEmpty(ip)).ToHashSet()!;
        _ = Task.Run(async () =>
        {
            Dictionary<string, string> found = [];
            try { found = await FindXwdbAsync(want, known!, healing); }
            catch { /* chỉ là tìm thêm */ }
            ui.BeginInvoke(() =>
            {
                discovering = false;
                if (found.Count == 0) return;
                foreach (var (s, a) in found) Store.Meta(s).Xwdb = a;
                Store.Save();
                foreach (var addr in serialStates.Where(kv => kv.Value == "unauthorized" && found.ContainsKey(AdbClient.SplitAddr(kv.Key).Serial)).Select(kv => kv.Key).ToList())
                    TryHealViaXwdb(addr);
            });
        });
        return true;
    }

    /// <summary>serial USB → "ip:15555" của xwdb cho các máy trong <paramref name="want"/>. hide: địa chỉ đang kết nối tạm (không nhận thành máy).</summary>
    public static async Task<Dictionary<string, string>> FindXwdbAsync(HashSet<string> want, HashSet<string> skipIps, System.Collections.Concurrent.ConcurrentDictionary<string, byte> hide)
    {
        var found = new Dictionary<string, string>();
        foreach (var ip in await OpenXwdbHostsAsync(skipIps))
        {
            if (found.Count == want.Count) break;
            var a = ip + ":15555";
            hide[a] = 0;
            try
            {
                if (!(await AdbClient.RunAsync(["connect", a], 8000)).Out.Contains("connected to")) continue;
                string ids = "";
                for (int i = 0; i < 3 && ids == ""; i++)
                    try { ids = await AdbClient.ShellAsync(a, "su -c 'cat /config/usb_gadget/*/strings/0x409/serialnumber' 2>/dev/null; getprop ro.boot.serialno; getprop ro.serialno", 8000); } catch { await Task.Delay(800); }
                var match = ids.Split('\n').Select(x => x.Trim()).FirstOrDefault(want.Contains);
                if (match != null) found[match] = a;
            }
            finally
            {
                await AdbClient.RunAsync(["disconnect", a], 5000);
                hide.TryRemove(a, out _);
            }
        }
        return found;
    }

    /// <summary>Các IP trong mạng LAN (các card mạng của PC) đang mở cổng 15555 của xwdb, trừ IP đã biết.</summary>
    static async Task<List<string>> OpenXwdbHostsAsync(HashSet<string> skip) => (await ScanLanAsync([15555], skip)).Select(o => o.Ip).ToList();

    /// <summary>Cấy lại khoá qua xwdb, ngắt xwdb, kết nối lại USB, đóng hộp thoại "Cho phép gỡ lỗi USB" còn treo. "" = thành công.</summary>
    public static async Task<string> HealViaXwdbAsync(string usbAddr, string xw, string? expectAid)
    {
        string r;
        try { r = await FixKeyViaXwdbAsync(xw, expectAid); }
        finally { await AdbClient.RunAsync(["disconnect", xw], 8000); }
        if (r != "") return r;
        await AdbClient.RunAsync([.. AdbClient.Sel(usbAddr), "reconnect"], 8000); // USB xác thực lại với khoá vừa cấy
        for (int i = 0; i < 15; i++)
        {
            await Task.Delay(1000);
            string top;
            try { top = await AdbClient.ShellAsync(usbAddr, "dumpsys activity activities | grep -m1 -E 'mResumedActivity|ResumedActivity:'", 8000); }
            catch { continue; } // chưa vào lại / còn chờ cho phép
            // hộp thoại cũ vẫn nằm trên màn hình (nó chỉ tự đóng khi có người bấm): BACK = từ chối lượt hỏi cũ, adbd bỏ qua
            if (top.Contains("UsbDebuggingActivity")) try { await AdbClient.ShellAsync(usbAddr, "input keyevent 4", 8000); } catch { }
            return "";
        }
        return "USB vẫn chưa được cho phép sau khi cấy khoá";
    }

    static async Task<string> FixKeyViaXwdbAsync(string xw, string? expectAid)
    {
        var c = await AdbClient.RunAsync(["connect", xw], 10000);
        if (!c.Out.Contains("connected to")) return c.Out;
        // đúng máy? (IP có thể đã cấp cho máy khác)
        string aid = "";
        for (int i = 0; i < 5 && aid == ""; i++)
        {
            try { aid = (await AdbClient.ShellAsync(xw, "settings get secure android_id", 8000)).Trim(); } catch { await Task.Delay(1000); }
        }
        if (aid == "") return "xwdb không trả lời";
        if (!string.IsNullOrEmpty(expectAid) && !aid.Equals(expectAid, StringComparison.OrdinalIgnoreCase)) return $"{xw} là máy khác";
        try { await AdbClient.ShellAsync(xw, "settings put global adb_allowed_connection_time 0", 8000); } catch { }
        var k = await AdbClient.PersistAdbKeyAsync(xw);
        return k.Ok ? "" : k.Msg;
    }

    async Task ProbeAsync(string addr)
    {
        probing.Add(addr);
        bool booting = false;
        try
        {
            string text = "";
            Exception? lastErr = null;
            // hỏi theo lô (tránh 40–100 máy cùng lúc làm máy bận trả lời quá hạn)
            using (await Slot.TakeAsync(probeLimiter, SlotMs, cts.Token))
            {
                for (int i = 0; i < 3 && text == ""; i++)
                {
                    try
                    {
                        text = await AdbClient.ShellAsync(addr, "getprop ro.serialno; getprop ro.product.model; getprop ro.product.manufacturer; getprop ro.build.version.release; getprop ro.build.version.sdk; echo \"SU=$(which su 2>/dev/null)\"; echo \"UID=$(id -u)\"; echo \"BOOT=$(getprop sys.boot_completed)\"", 20000, cts.Token);
                    }
                    catch (Exception e) when (!cts.IsCancellationRequested) { lastErr = e; await Task.Delay(1500, cts.Token); }
                }
                if (text == "") throw lastErr ?? new Exception("không đọc được thông tin");
                // adb có mặt rất sớm khi máy khởi động lại, trước khi Android chạy xong: mở luồng lúc đó là scrcpy-server chết
                // (dịch vụ hệ thống chưa có). Chờ máy khởi động xong rồi mới nhận.
                booting = text.Contains("BOOT=") && !text.Contains("BOOT=1");
                // Android ID đọc riêng: nếu chậm/lỗi vẫn nhận máy bình thường
                if (!booting) try { text += await AdbClient.ShellAsync(addr, "echo \"AID=$(settings get secure android_id 2>/dev/null)\"", 15000, cts.Token); } catch { }
                // kết nối qua mạng (WiFi / OTG-LAN): đọc serial USB thật của máy (cần root) để nhận đúng ô máy đã có khi cắm USB
                if (!booting && AdbClient.IsWifiSerial(addr))
                    try { text += await AdbClient.ShellAsync(addr, "echo \"USBSN=$(su -c 'cat /config/usb_gadget/*/strings/0x409/serialnumber /sys/class/android_usb/android0/iSerial' 2>/dev/null | head -n1)\"", 10000, cts.Token); } catch { }
            }
            if (serialStates.GetValueOrDefault(addr) != "device") return;
            if (booting) { ShowBooting(addr); return; }
            using var _op = StallWatch.Op("nhận máy (sau khi đọc thông tin)");
            ClearProbeError(addr);
            var lines = text.Split('\n').Select(s => s.Trim()).ToArray();
            var aidM = Regex.Match(text, @"AID=([0-9a-f]{6,})", RegexOptions.IgnoreCase);
            var androidId = aidM.Success ? aidM.Groups[1].Value.ToLowerInvariant() : "";
            var type = AdbClient.IsWifiSerial(addr) ? "wifi" : "usb";
            var hwId = ResolveId(lines.ElementAtOrDefault(0) ?? "", androidId, type, addr, Regex.Match(text, @"USBSN=([0-9A-Za-z]{6,})").Groups[1].Value);
            if (byId.TryGetValue("pending:" + addr, out var pend)) Remove(pend);
            if (!byId.TryGetValue(hwId, out var d)) { d = new PhoneDevice(hwId); Add(d); }
            d.Model = lines.ElementAtOrDefault(1) ?? ""; d.Manufacturer = lines.ElementAtOrDefault(2) ?? "";
            d.Android = lines.ElementAtOrDefault(3) ?? ""; d.Sdk = int.TryParse(lines.ElementAtOrDefault(4), out var sdk) ? sdk : 0;
            d.Root = Regex.IsMatch(text, @"SU=\S+") || text.Contains("UID=0");
            d.AndroidId = androidId;
            d.Transports[addr] = type;
            serialToId[addr] = hwId;
            var meta = Store.Meta(hwId);
            if (androidId != "" && meta.AndroidId != androidId) { meta.AndroidId = androidId; Store.Save(); }
            if (type == "wifi") RememberWifi(hwId, addr);
            // OTG/LAN: máy đã có mạng dây (eth0) mà vẫn chạy gnirehtet (chia Internet từ PC qua USB, VPN tun0) thì mọi kết nối
            // bị ép vào tun0 — box gạt sang LAN là không còn USB nên máy mất Internet hẳn (đã gặp: 5/20 máy Note 9). Dừng nó để
            // Android dùng mạng dây; gnirehtet chạy lại được khi box về USB.
            if (type == "wifi" && Store.Settings.LanAuto)
                _ = Task.Run(async () =>
                {
                    try { await AdbClient.ShellAsync(addr, "ip -o -f inet addr show eth0 2>/dev/null | grep -q inet && ip -o link show tun0 >/dev/null 2>&1 && pidof com.genymobile.gnirehtet >/dev/null && am force-stop com.genymobile.gnirehtet; true", 15000); } catch { }
                });
            // chế độ OTG/LAN: máy root cắm USB lần đầu → tự bật adb qua mạng (1 lần/máy); chuyển box sang OTG là máy tự hiện lại
            if (Store.Settings.LanAuto && type == "usb" && d.Root && !meta.LanReady) _ = Task.Run(() => PrepareLanAsync(d, addr));
            // máy root: kiểm tra khoá uỷ quyền của PC mỗi lần nhận máy (1 lần/máy/lần chạy) và cấy lại nếu mất → không bao giờ
            // hỏi lại, kể cả box không màn hình. Android 11+ còn tự thu hồi khoá không dùng sau 7 ngày (đã gặp: 18 máy Note 8
            // LOS 18.1 cùng hỏi "Cho phép gỡ lỗi USB") → tắt thời hạn đó (adb_allowed_connection_time = 0: không bao giờ hết hạn).
            if (keyChecked.TryAdd(hwId, 0))
                _ = Task.Run(async () =>
                {
                    if (d.Sdk >= 30)
                        try { await AdbClient.ShellAsync(addr, "[ \"$(settings get global adb_allowed_connection_time)\" = 0 ] || settings put global adb_allowed_connection_time 0", 10000); } catch { }
                    if (!d.Root || !Store.Settings.AutoPersistKey) return;
                    // xwdb của Xiaowei (nghe 15555 qua WiFi): nhớ lại để tự cấp quyền khi ADB USB bị "chờ cho phép"
                    if (type == "usb")
                    {
                        string? xw = null;
                        try { xw = await AdbClient.ShellAsync(addr, "su -c 'pidof xwdb >/dev/null && ip -f inet addr show wlan0 | grep -m1 -o \"inet [0-9.]*\"'; echo XW_DONE", 10000); } catch { }
                        if (xw != null && xw.Contains("XW_DONE"))
                        {
                            var ip = Regex.Match(xw, @"inet ([\d.]+)");
                            var xwAddr = ip.Success ? ip.Groups[1].Value + ":15555" : null;
                            if (xwAddr != meta.Xwdb) ui.Invoke(() => { meta.Xwdb = xwAddr; Store.Save(); });
                        }
                    }
                    var r = await AdbClient.PersistAdbKeyAsync(addr);
                    if (r.Ok && !meta.KeyPushed) ui.Invoke(() => { meta.KeyPushed = true; Store.Save(); });
                    if (!r.Ok) keyChecked.TryRemove(hwId, out _);
                });
            // boxphone không nút nguồn: tự cài autoboot (máy root) nếu chưa có, để máy không kẹt ở màn hình sạc
            d.AutoBootTarget = AutoBoot.Applies(d.Root, d.Sdk);
            if (d.AutoBootTarget && !AutoBoot.Done(hwId))
                _ = Task.Run(async () =>
                {
                    var r = await AutoBoot.EnsureAsync(hwId, addr);
                    if (r.Ok) ui.BeginInvoke(() => { d.AutoBootOk = true; d.Changed(); });
                });
            else if (d.AutoBootTarget) d.AutoBootOk = true;
            // chế độ "chỉ nhập từ PC": bàn phím có thể bị đổi khi máy khởi động lại → chọn lại
            if (meta.PcKeyboard) _ = Task.Run(async () => { try { await PcKeyboard.EnsureAsync(addr); } catch { } });
            // tắt màn hình thật khi kết nối → máy phải thức khi cắm sạc (thay cho stay_awake của scrcpy); chỉ đổi khi đang tắt
            if (Store.Settings.ScreenOffOnConnect)
                _ = Task.Run(async () => { try { await AdbClient.ShellAsync(addr, "[ \"$(settings get global stay_on_while_plugged_in)\" = 0 ] && settings put global stay_on_while_plugged_in 7; true", 10000); } catch { } });
            ChooseTransport(d);
            RefreshInfo(d);
            Changed(d);
        }
        catch (OperationCanceledException) { }
        catch (Exception e) { SetProbeError(addr, e.Message); }
        finally { probing.Remove(addr); }
    }

    /// <summary>Máy đang khởi động (adb đã có nhưng Android chưa chạy xong): hiện ô "Đang khởi động…", hỏi lại sau 3 giây.</summary>
    void ShowBooting(string addr)
    {
        var pid = "pending:" + addr;
        if (!byId.TryGetValue(pid, out var d))
        {
            d = new PhoneDevice(pid) { Pending = true, ActiveAddr = addr, Model = addr };
            d.Transports[addr] = AdbClient.IsWifiSerial(addr) ? "wifi" : "usb";
            Add(d);
        }
        d.Status = "error"; // giữ ô khi adb vẫn báo "device" (xem OnTrack)
        d.Error = "Máy đang khởi động… (chờ Android chạy xong rồi tự kết nối)";
        Changed(d);
        d.RestartCts?.Cancel();
        d.RestartCts = new CancellationTokenSource();
        var tok = d.RestartCts.Token;
        _ = Task.Delay(3000, tok).ContinueWith(t =>
        {
            if (t.IsCanceled) return;
            ui.BeginInvoke(() => { if (serialStates.GetValueOrDefault(addr) == "device" && !serialToId.ContainsKey(addr) && !probing.Contains(addr)) _ = ProbeAsync(addr); });
        }, TaskScheduler.Default);
    }

    // Máy chưa đọc được thông tin: hiện ô báo lỗi (không bao giờ bỏ máy im lặng) và tự thử lại
    void SetProbeError(string addr, string msg)
    {
        var pid = "pending:" + addr;
        if (!byId.TryGetValue(pid, out var d))
        {
            d = new PhoneDevice(pid) { Pending = true, ActiveAddr = addr, Model = addr };
            d.Transports[addr] = AdbClient.IsWifiSerial(addr) ? "wifi" : "usb";
            Add(d);
        }
        d.Status = "error";
        d.ProbeFails++;
        d.Error = $"Không đọc được thông tin máy ({msg}) — đang thử lại…";
        probeErrors[addr] = msg;
        Changed(d);
        var delay = Math.Min(5000 * d.ProbeFails, 30000);
        d.RestartCts?.Cancel();
        d.RestartCts = new CancellationTokenSource();
        var tok = d.RestartCts.Token;
        _ = Task.Delay(delay, tok).ContinueWith(t =>
        {
            if (t.IsCanceled) return;
            ui.BeginInvoke(() => { if (serialStates.GetValueOrDefault(addr) == "device" && !serialToId.ContainsKey(addr) && !probing.Contains(addr)) _ = ProbeAsync(addr); });
        }, TaskScheduler.Default);
    }

    void ClearProbeError(string addr)
    {
        probeErrors.Remove(addr);
        if (byId.TryGetValue("pending:" + addr, out var d)) { d.RestartCts?.Cancel(); Remove(d); }
    }

    /// <summary>
    /// Định danh ổn định của máy = SERIAL USB mà adb thấy (do bootloader / phần cứng cấp — giống Xiaowei). Nó KHÔNG đổi khi
    /// cập nhật Android, cài ROM mới hay khôi phục cài đặt gốc. Trước đây (≤ 2.0.7) dùng ro.serialno + Android ID: ROM nhân
    /// bản cho nhiều máy CÙNG ro.serialno, còn Android ID đổi sau mỗi lần cài ROM → máy bị coi là máy khác, mất số thứ tự.
    /// Máy qua WiFi (serial là ip:port) được gắn vào máy USB đã biết nhờ địa chỉ WiFi đã nhớ hoặc ro.serialno + Android ID.
    /// </summary>
    string ResolveId(string serialno, string aid, string type, string addr, string usbSn = "")
    {
        serialno = serialno.Trim();
        if (serialno == "unknown") serialno = "";
        var aid12 = aid[..Math.Min(12, aid.Length)];
        var all = Store.State.Devices;
        if (type == "usb")
        {
            var (usb, tid) = AdbClient.SplitAddr(addr);
            // 2 kết nối USB trùng cả serial USB (máy nhân bản ở mức phần cứng — hiếm) → phân biệt thêm bằng Android ID
            var id = tid == null ? usb : $"{usb}#{(aid12 != "" ? aid12 : "t" + tid)}";
            MigrateOldEntries(id, usb, serialno, aid, aid12);
            var m = Store.Meta(id);
            if (serialno != "" && m.SerialNo != serialno) { m.SerialNo = serialno; Store.Save(); }
            return id;
        }
        // đọc được serial USB thật (máy root): cùng định danh như khi cắm USB → cùng ô, cùng số thứ tự. Đúng cả với máy chưa
        // từng cắm USB vào PC này và ROM nhân bản ro.serialno / Android ID (box OTG-LAN: máy chỉ còn đường mạng).
        if (usbSn != "") return all.Keys.FirstOrDefault(k => k.StartsWith(usbSn + "#", StringComparison.Ordinal)) ?? usbSn;
        // WiFi: địa chỉ đã nhớ của đúng máy này (Android ID khớp) → máy đó
        foreach (var (k, m) in all)
            if (m.Wifi == addr && (aid == "" || string.IsNullOrEmpty(m.AndroidId) || m.AndroidId == aid)) return k;
        // cùng ro.serialno + Android ID với một máy đã biết (vd. vừa chuyển USB → WiFi)
        if (serialno != "" && aid != "")
            foreach (var (k, m) in all)
                if (m.SerialNo == serialno && m.AndroidId == aid) return k;
        return serialno != "" ? $"wifi:{serialno}#{aid12}" : "wifi:" + addr;
    }

    /// <summary>
    /// Chuyển mục cũ (bản ≤ 2.0.7 đặt theo ro.serialno / "serial#androidId" / "aid:…") của CHÍNH máy này sang định danh
    /// serial USB, giữ số thứ tự / tên / nhóm. Có nhiều mục cũ (máy từng bị tách nhầm) → giữ mục có số nhỏ nhất, bỏ mục thừa.
    /// </summary>
    void MigrateOldEntries(string id, string usb, string serialno, string aid, string aid12)
    {
        var all = Store.State.Devices;
        bool Mine(string k, DeviceMeta m) => k != id && !byId.ContainsKey(k) && (
            k.StartsWith(usb + "#", StringComparison.Ordinal) || k.StartsWith(usb + "~", StringComparison.Ordinal)
            || (serialno != "" && aid12 != "" && k == $"{serialno}#{aid12}")
            || (serialno != "" && k == serialno && serialno != usb && (string.IsNullOrEmpty(m.AndroidId) || m.AndroidId == aid))
            || (aid != "" && k == "aid:" + aid));
        var old = all.Where(kv => Mine(kv.Key, kv.Value)).ToList();
        if (old.Count == 0) return;
        if (!all.ContainsKey(id))
        {
            var keep = old.OrderBy(kv => kv.Value.Num > 0 ? kv.Value.Num : int.MaxValue).First().Value;
            if (keep.Label == "") keep.Label = old.Select(kv => kv.Value.Label).FirstOrDefault(l => l != "") ?? "";
            keep.KeyPushed |= old.Any(kv => kv.Value.KeyPushed);
            all[id] = keep;
        }
        foreach (var (k, _) in old)
        {
            all.Remove(k);
            if (Store.State.Solo != null) Store.State.Solo = Store.State.Solo.Select(x => x == k ? id : x).Distinct().ToList();
        }
        Store.Save();
    }
    void RememberWifi(string hwId, string addr)
    {
        // 1 địa chỉ chỉ thuộc về 1 máy: router cấp lại IP cũ cho máy khác → máy cũ quên địa chỉ đó (nếu không thì tra theo địa chỉ ra
        // 2 máy, và cứ tự nối lại nhầm máy)
        foreach (var (k, m) in Store.State.Devices) if (k != hwId && m.Wifi == addr) m.Wifi = null;
        Store.Meta(hwId).Wifi = addr;
        if (!Store.State.WifiHistory.Contains(addr)) Store.State.WifiHistory.Add(addr);
        Store.Save();
    }

    void Detach(PhoneDevice d, string addr)
    {
        d.Transports.Remove(addr);
        if (d.ActiveAddr == addr) { d.ActiveAddr = null; StopSessions(d); }
        ChooseTransport(d);
        Changed(d);
    }

    void ChooseTransport(PhoneDevice d)
    {
        // người dùng đã chọn riêng cho máy này (chuyển USB ↔ WiFi) → theo máy; chưa thì theo cài đặt chung
        var own = d.Pending ? null : Store.State.Devices.GetValueOrDefault(d.Id)?.Prefer;
        var prefer = (own ?? Store.Settings.PreferTransport) == "wifi" ? "wifi" : "usb";
        string? best = null;
        foreach (var (addr, type) in d.Transports)
            if (best == null || (type == prefer && d.Transports[best] != prefer)) best = addr;
        if (best == d.ActiveAddr)
        {
            if (best == null) { d.Status = "offline"; d.Error = "Mất kết nối"; }
            return;
        }
        if (d.ActiveAddr != null) StopSessions(d);
        d.ActiveAddr = best;
        if (best == null) { d.Status = "offline"; d.Error = "Mất kết nối"; return; }
        d.RestartDelayMs = 1000;
        d.StartFails = 0; // kết nối mới (cắm lại / đổi USB↔WiFi): thử lại nhanh từ đầu
        d.HqFails = 0;    // đang phóng to: luồng nét cũng được thử lại đủ số lần trên đường mới
        EnsureThumb(d);
        if (d.HqRefs > 0) EnsureHq(d);
    }

    /// <summary>Đổi "ưu tiên kết nối" trong Cài đặt = áp dụng cho mọi máy → bỏ các lựa chọn riêng từng máy trước đó.</summary>
    public void ReapplyTransportPreference()
    {
        foreach (var m in Store.State.Devices.Values) m.Prefer = null;
        Store.Save();
        foreach (var d in byId.Values.Where(x => !x.Pending).ToList()) { ChooseTransport(d); Changed(d); }
    }

    // ---------- phiên scrcpy ----------
    /// <summary>Luồng lưới có truyền hình không: không khi tạm dừng xem / bị ẩn, và không khi đang phóng to.</summary>
    static bool ThumbWantsVideo(PhoneDevice d) => SingleAddr == null && !d.Paused && !d.SoloHidden && d.HqRefs == 0; // 1 máy: chỉ luồng nét của màn hình lớn

    const string SwEncoder = "OMX.google.h264.encoder";
    // mặc định: bộ mã hoá PHẦN CỨNG của máy (chọn qua list_encoders, tránh c2.android.* / OMX.google.*);
    // chỉ dùng phần mềm khi người dùng bật hẳn trong Cài đặt. Máy báo lỗi bộ mã hoá → dùng mặc định của máy.
    static string? GridEncoder(PhoneDevice d) => Store.Settings.SoftwareEncoder && !d.NoSwEncoder ? SwEncoder : null;
    static bool PreferHw(PhoneDevice d) => !Store.Settings.SoftwareEncoder && !d.NoSwEncoder;

    /// <summary>Lỗi khởi động do máy không có bộ mã hoá đã chọn → ghi nhớ và dùng bộ mã hoá mặc định.</summary>
    static bool EncoderMissing(ScrcpySession s, string error) =>
        s.UsedEncoder != null && (error + "\n" + s.LogText).Contains("encoder", StringComparison.OrdinalIgnoreCase)
        && (error + "\n" + s.LogText).Contains("not found", StringComparison.OrdinalIgnoreCase);

    /// <summary>
    /// scrcpy-server chết trong mã native của bộ mã hoá khi có video_codec_options (S20+ SM-G985F, Exynos 990, Android 13:
    /// "stack corruption detected (-fstack-protector)" + Aborted) → máy đó không bao giờ lên hình. Bỏ tuỳ chọn cho máy này.
    /// </summary>
    static bool CodecOptionsCrash(ScrcpySession s, string error) =>
        s.Options.Video && s.Options.CodecOptions
        && System.Text.RegularExpressions.Regex.IsMatch(error + "\n" + s.LogText, @"stack corruption|Fatal signal|\bAborted\b|SIGSEGV|SIGABRT");

    /// <summary>Học từ lỗi của phiên (bộ mã hoá thiếu / chết vì tuỳ chọn): true = đã đổi cấu hình máy, nên thử lại ngay.</summary>
    static bool LearnFromFailure(PhoneDevice d, ScrcpySession s, string error)
    {
        if (EncoderMissing(s, error)) { d.NoSwEncoder = true; return true; }
        if (CodecOptionsCrash(s, error)) { d.NoCodecOptions = true; return true; }
        return false;
    }

    ScrcpyOptions ThumbOptions(PhoneDevice d)
    {
        var s = Store.Settings;
        return new ScrcpyOptions
        {
            // KHÔNG dùng stay_awake của scrcpy: nó bắt bước dọn dẹp (CleanUp) của server đọc/ghi cài đặt qua API ẩn — ngay sau
            // khi máy khởi động lại API đó chưa sẵn sàng → server chết (NullPointerException) → máy vừa reboot không vào được.
            // Giữ máy thức bằng lệnh settings thường (EnsureStayOn) thay thế.
            MaxSize = s.ThumbMaxSize, BitRate = s.ThumbBitRate, MaxFps = s.ThumbFps, PowerOn = s.PowerOnConnect,
            StayAwake = false, Video = ThumbWantsVideo(d), Encoder = GridEncoder(d), PreferHardware = PreferHw(d), CodecOptions = !d.NoCodecOptions,
        };
    }

    ScrcpyOptions HqOptions(PhoneDevice d)
    {
        var s = Store.Settings;
        return new ScrcpyOptions { MaxSize = s.HqMaxSize, BitRate = s.HqBitRate, MaxFps = s.HqFps, PowerOn = s.PowerOnConnect, PreferHardware = !d.NoSwEncoder, CodecOptions = !d.NoCodecOptions };
    }

    void EnsureThumb(PhoneDevice d)
    {
        using var _op = StallWatch.Op("mở luồng lưới");
        if (stopping || d.Thumb != null || d.ActiveAddr == null || d.Pending || IsRecovery(d)) return;
        d.RestartCts?.Cancel();
        var sess = new ScrcpySession(d.ActiveAddr, ThumbOptions(d));
        d.Thumb = sess;
        d.Status = "connecting";
        d.Error = "";
        Changed(d);
        if (d.ThumbDecoder == null)
        {
            d.ThumbDecoder = new H264Decoder(threads: 1);
            d.ThumbDecoder.NeedKeyFrame += () => d.Thumb?.RequestKeyFrame();
        }
        var dec = d.ThumbDecoder;
        dec.Resume();
        // ô ngoài vùng nhìn / đang tạm dừng toàn bộ: không giải mã (giữ cấu hình, chờ keyframe khi xem lại)
        sess.Packet += (isConfig, isKey, data) =>
        {
            // phiên cũ chỉ còn giữ điều khiển (PrevThumb) trong lúc phiên này mở: hình của nó không được trộn vào bộ giải mã chung
            // (trộn P-frame của 2 luồng → hình vỡ tới keyframe kế tiếp, có khi 20 giây)
            if (d.Thumb != sess) return;
            if (isConfig || (d.Visible && PhoneDevice.Live)) dec.Feed(isConfig, isKey, data);
            else dec.Resume();
        };
        sess.SizeChanged += (w, h) => ui.BeginInvoke(() => { d.VideoW = w; d.VideoH = h; Changed(d); });
        sess.ClipboardReceived += t => ui.BeginInvoke(() => Clipboard?.Invoke(d, t));
        // chưa chạy được lần nào mà đã đóng = lỗi khởi động: để tác vụ bên dưới xử lý (nó biết rõ lý do và đếm số lần lỗi). Trước đây
        // tin "đã đóng" tới trước nên lỗi không bao giờ được đếm / hiện: máy hỏng ROM cứ quay vòng "đang kết nối" mãi
        sess.Ended += reason => ui.BeginInvoke(() => { if (sess.Started) OnThumbEnded(d, sess, reason); });
        _ = Task.Run(async () =>
        {
            try
            {
                // giới hạn số máy khởi động cùng lúc, nhưng nhả chỗ ngay khi server đã được chạy trên máy: phần chờ server
                // mở kết nối (máy vừa reboot có thể chậm tới vài chục giây) không được giữ chỗ của các máy khác
                using (var slot = await Slot.TakeAsync(startLimiter, SlotMs, cts.Token))
                    if (!sess.Closed) await sess.StartAsync(cts.Token, slot.Release);
                await ui.InvokeAsync(() =>
                {
                    if (d.Thumb != sess) return;
                    d.Status = "online"; d.Error = ""; d.RestartDelayMs = 1000;
                    d.StartFails = 0; d.LastStartError = "";
                    RetirePrevThumb(d); // phiên mới đã nhận điều khiển → đóng phiên cũ
                    if (!sess.Options.Video) { d.VideoW = d.VideoW == 0 ? sess.Width : d.VideoW; }
                    StartWatch(d);
                    Changed(d);
                });
                // mặc định tắt màn hình thật của điện thoại (vẫn truyền hình về máy tính); thoát app màn hình tự bật lại
                if (Store.Settings.ScreenOffOnConnect) { await Task.Delay(600); sess.Send(ControlMessages.DisplayPower(false)); }
            }
            catch (OperationCanceledException) when (cts.IsCancellationRequested) { sess.Dispose(); } // thoát app
            catch (ObjectDisposedException) when (sess.Disposed) { } // tự mình đóng khi nó đang mở (đổi chế độ / đổi đường kết nối): không phải lỗi
            catch (Exception e)
            {
                ScrcpySession.ForgetPushed(sess.Addr); // lần thử lại sẽ kiểm tra/push lại server
                bool current = false;
                await ui.InvokeAsync(() =>
                {
                    if (d.Thumb != sess) return;
                    current = true;
                    if (LearnFromFailure(d, sess, e.Message)) d.RestartDelayMs = 300; // thử lại ngay với cấu hình an toàn hơn
                    else
                    {
                        d.Error = e.Message;
                        d.StartFails++;
                        d.LastStartError = e.Message;
                        // lỗi lặp lại: giữ báo lỗi trên ô và thử thưa dần — 5, 10, 15… tối đa 30 giây (máy vừa khởi động lại thường
                        // chỉ cần thêm vài giây; trước đây chờ hẳn 1 phút sau 3 lần lỗi nên máy reboot xong rất lâu mới điều khiển được)
                        if (d.StartFails >= 3) d.RestartDelayMs = Math.Min(5000 * (d.StartFails - 2), 30000);
                    }
                    OnThumbEnded(d, sess, e.Message); // hẹn thử lại
                });
                if (current) WriteStartLog(d, sess, e.Message); // máy vừa bị rút / đã có phiên khác: không phải lỗi khởi động
                sess.Dispose();
            }
        });
    }

    /// <summary>
    /// Ghi nhật ký khi không khởi động được scrcpy-server: data/logs/scrcpy-&lt;serial&gt;.log (dòng lệnh + đầu ra của server).
    /// Người dùng gửi kèm tệp này khi báo lỗi.
    /// </summary>
    static void WriteStartLog(PhoneDevice d, ScrcpySession sess, string error)
    {
        try
        {
            var dir = Path.Combine(Store.DataDir, "logs");
            Directory.CreateDirectory(dir);
            var name = string.Concat(sess.Addr.Select(c => char.IsLetterOrDigit(c) || c is '.' or '-' ? c : '_'));
            var file = Path.Combine(dir, $"scrcpy-{name}.log");
            if (File.Exists(file) && new FileInfo(file).Length > 256 * 1024) File.Delete(file); // giữ tệp nhỏ
            File.AppendAllText(file,
                $"===== {DateTime.Now:yyyy-MM-dd HH:mm:ss} · ControlPhone {typeof(DeviceManager).Assembly.GetName().Version?.ToString(3)} · " +
                $"{d.Manufacturer} {d.Model} · Android {d.Android} (SDK {d.Sdk}) · lần lỗi liên tiếp: {d.StartFails}\n" +
                $"Lỗi: {error}\n{sess.LogText}\n\n");
        }
        catch { /* nhật ký không bắt buộc */ }
    }

    // ---------- tăng tốc máy đang trỏ chuột ----------
    const int BoostFps = 30, MaxBoosts = 2;

    /// <summary>
    /// Máy đang được trỏ chuột / điều khiển: mở thêm 1 luồng 30 khung/giây (lưới vẫn chạy thưa cho nhẹ — giống Xiaowei:
    /// cả lưới chỉ 2 khung/giây, máy đang thao tác thì mượt). Bật: đổi sang luồng mới chỉ khi nó đã có hình (không chớp đen).
    /// Tắt: trễ vài giây (rê chuột qua lại không phải mở luồng liên tục).
    /// </summary>
    public void SetBoost(PhoneDevice d, bool on)
    {
        using var _op = StallWatch.Op("bật/tắt tăng tốc");
        if (!on)
        {
            if (d.Boost == null) return;
            d.BoostOffCts?.Cancel();
            d.BoostOffCts = new CancellationTokenSource();
            var tok = d.BoostOffCts.Token;
            _ = Task.Delay(4000, tok).ContinueWith(t => { if (!t.IsCanceled) ui.BeginInvoke(() => ClearBoost(d)); }, TaskScheduler.Default);
            return;
        }
        d.BoostOffCts?.Cancel();
        if (d.Boost != null || stopping || d.Pending || d.ActiveAddr == null || !d.IsOnline || !ThumbWantsVideo(d) || IsRecovery(d)) return;
        if (Store.Settings.ThumbFps >= 20) return; // lưới đã mượt sẵn
        foreach (var o in byId.Values.Where(x => x.Boost != null).OrderBy(x => x.BoostSince).Skip(MaxBoosts - 1).ToList()) ClearBoost(o);
        var s = Store.Settings;
        var sess = new ScrcpySession(d.ActiveAddr, new ScrcpyOptions
        {
            MaxSize = s.ThumbMaxSize, BitRate = Math.Max(s.ThumbBitRate, 1_000_000), MaxFps = BoostFps, PowerOn = false, StayAwake = false, Video = true,
            Encoder = GridEncoder(d), PreferHardware = PreferHw(d), CodecOptions = !d.NoCodecOptions,
        });
        d.Boost = sess;
        d.BoostSince = Environment.TickCount64;
        d.BoostDecoder ??= new H264Decoder(threads: 1);
        var dec = d.BoostDecoder;
        dec.Resume();
        long frames0 = dec.Output.Frames;
        bool ready = false;
        sess.Packet += (isConfig, isKey, data) =>
        {
            if (d.Boost != sess) return;
            dec.Feed(isConfig, isKey, data);
            if (!ready && dec.Output.Frames > frames0)
            {
                ready = true;
                ui.BeginInvoke(() => { if (d.Boost == sess) { d.BoostReady = true; dec.Output.MarkDirty(); } });
            }
        };
        sess.Ended += reason => ui.BeginInvoke(() => { LearnFromFailure(d, sess, reason); if (d.Boost == sess) ClearBoost(d); });
        _ = Task.Run(async () =>
        {
            try { await sess.StartAsync(cts.Token); }
            catch (Exception e)
            {
                _ = ui.BeginInvoke(() => { LearnFromFailure(d, sess, e.Message); if (d.Boost == sess) ClearBoost(d); });
                sess.Dispose();
            }
        });
    }

    void ClearBoost(PhoneDevice d)
    {
        using var _op = StallWatch.Op("đóng luồng tăng tốc");
        var b = d.Boost;
        if (b == null) return;
        d.Boost = null;
        d.BoostReady = false;
        d.BoostOffCts?.Cancel();
        d.ThumbDecoder?.Output.MarkDirty(); // ô quay về luồng lưới: vẽ ngay khung gần nhất
        b.Dispose();
        // rê chuột qua cả trăm máy: mỗi máy từng giữ mãi một bộ giải mã riêng → trả bộ nhớ lại ngay
        var dec = d.BoostDecoder;
        d.BoostDecoder = null;
        dec?.Dispose();
    }

    // Máy vừa đóng phóng to: giữ bộ giải mã nét của vài máy gần nhất (mở lại là có ngay hình cũ), máy cũ hơn thì trả bộ nhớ.
    // Trước đây giữ mãi cho MỌI máy từng phóng to: càng xem nhiều máy app càng ngốn RAM.
    const int KeepHqDecoders = 3;
    readonly List<PhoneDevice> hqRecent = [];

    void TrimHqDecoders(PhoneDevice justClosed)
    {
        hqRecent.Remove(justClosed);
        hqRecent.Add(justClosed);
        for (int i = 0; i < hqRecent.Count && hqRecent.Count > KeepHqDecoders;)
        {
            var o = hqRecent[i];
            if (o.HqRefs > 0) { i++; continue; } // đang phóng to lại
            hqRecent.RemoveAt(i);
            var dec = o.HqDecoder;
            o.HqDecoder = null;
            dec?.Dispose();
        }
    }

    void OnThumbEnded(PhoneDevice d, ScrcpySession sess, string reason)
    {
        using var _op = StallWatch.Op("luồng lưới đóng");
        // server kết nối được rồi mới báo "Video encoder ... not found" và thoát → máy không có bộ mã hoá phần mềm: dùng mặc định
        // server chết trong bộ mã hoá vì video_codec_options → bỏ tuỳ chọn cho máy này
        if (d.Thumb == sess && LearnFromFailure(d, sess, reason)) d.RestartDelayMs = 300;
        if (d.Thumb == sess)
        {
            d.Thumb = null;
            if (!stopping && d.ActiveAddr != null && serialToId.ContainsKey(d.ActiveAddr))
            {
                d.Status = "connecting";
                if (d.Error == "") d.Error = "Đang kết nối lại (" + reason + ")";
                var delay = d.RestartDelayMs;
                d.RestartDelayMs = Math.Min(d.RestartDelayMs * 2, 15000);
                d.RestartCts = new CancellationTokenSource();
                var tok = d.RestartCts.Token;
                _ = Task.Delay(delay, tok).ContinueWith(t => { if (!t.IsCanceled) ui.BeginInvoke(() => EnsureThumb(d)); }, TaskScheduler.Default);
            }
            Changed(d);
        }
    }

    void EnsureHq(PhoneDevice d)
    {
        if (stopping || d.Hq != null || d.ActiveAddr == null || d.Pending || IsRecovery(d)) return;
        var sess = new ScrcpySession(d.ActiveAddr, HqOptions(d));
        d.Hq = sess;
        if (d.HqDecoder == null)
        {
            d.HqDecoder = new H264Decoder(threads: 2);
            d.HqDecoder.NeedKeyFrame += () => d.Hq?.RequestKeyFrame();
        }
        var dec = d.HqDecoder;
        dec.Resume();
        sess.Packet += (isConfig, isKey, data) => { if (d.Hq == sess) dec.Feed(isConfig, isKey, data); };
        sess.ClipboardReceived += t => ui.BeginInvoke(() => Clipboard?.Invoke(d, t));
        sess.Ended += reason => ui.BeginInvoke(() =>
        {
            if (d.Hq != sess) return;
            d.Hq = null;
            bool learned = LearnFromFailure(d, sess, reason); // vd. bộ mã hoá chết vì video_codec_options → mở lại ngay không kèm
            if (d.HqRefs > 0 && d.HqFails < 3 && d.ActiveAddr != null && serialToId.ContainsKey(d.ActiveAddr))
                _ = Task.Delay(learned ? 300 : 1500).ContinueWith(_ => ui.BeginInvoke(() => { if (d.HqRefs > 0) EnsureHq(d); }));
        });
        _ = Task.Run(async () =>
        {
            try { await sess.StartAsync(cts.Token); _ = ui.BeginInvoke(() => d.HqFails = 0); }
            catch (ObjectDisposedException) when (sess.Disposed) { } // đóng phóng to trước khi luồng nét kịp mở: không phải lỗi
            catch (Exception e)
            {
                _ = ui.BeginInvoke(() =>
                {
                    if (LearnFromFailure(d, sess, e.Message)) { if (d.HqRefs > 0) _ = Task.Delay(300).ContinueWith(_ => ui.BeginInvoke(() => { if (d.HqRefs > 0) EnsureHq(d); })); return; }
                    d.HqFails++; Log?.Invoke($"Không mở được luồng nét ({LabelOf(d)}): {e.Message}", true);
                });
                ScrcpySession.ForgetPushed(sess.Addr);
                sess.Dispose();
            }
        });
    }

    /// <summary>Chạy lại riêng luồng lưới nếu chế độ hình (có/không) không còn đúng.</summary>
    void SyncThumbMode(PhoneDevice d)
    {
        if (d.Pending || d.ActiveAddr == null || IsRecovery(d)) return;
        if (!ThumbWantsVideo(d)) ClearBoost(d);
        var t = d.Thumb;
        if (t != null && t.Options.Video == ThumbWantsVideo(d)) return;
        d.RestartCts?.Cancel();
        // mở rồi đóng phóng to thật nhanh (bấm qua lần lượt nhiều máy): phiên cũ vẫn đang chạy và đúng chế độ cần → dùng lại luôn, khỏi
        // khởi động thêm một scrcpy-server trên điện thoại
        if (d.PrevThumb is { Running: true } prev && prev.Options.Video == ThumbWantsVideo(d))
        {
            d.PrevThumb = null;
            d.Thumb = prev;
            t?.Dispose();
            d.Status = "online"; d.Error = "";
            d.ThumbDecoder?.Resume();
            prev.RequestKeyFrame();
            StartWatch(d);
            Changed(d);
            return;
        }
        d.Thumb = null; // gỡ trước khi dừng để trình xử lý "đóng phiên" không tự kết nối lại
        // KHÔNG làm gián đoạn điều khiển: phiên cũ vẫn nhận chạm/phím cho tới khi phiên mới chạy xong mới đóng
        // (trước đây đóng ngay → khoảng ~1 giây không có phiên điều khiển nào, thao tác bị mất)
        if (t is { Running: true }) { d.PrevThumb?.Dispose(); d.PrevThumb = t; } else t?.Dispose();
        d.HasFrame = false;
        EnsureThumb(d);
        Changed(d);
    }

    /// <summary>Phiên mới đã chạy (hoặc hỏng): đóng phiên cũ đang tạm giữ điều khiển.</summary>
    static void RetirePrevThumb(PhoneDevice d)
    {
        var p = d.PrevThumb;
        d.PrevThumb = null;
        p?.Dispose();
    }

    void StopSessions(PhoneDevice d)
    {
        ClearBoost(d);
        RetirePrevThumb(d);
        d.RestartCts?.Cancel();
        var t = d.Thumb; var h = d.Hq;
        d.Thumb = null; d.Hq = null;
        t?.Dispose(); h?.Dispose();
    }

    public void RestartSessions(PhoneDevice d)
    {
        if (IsRecovery(d))
        {
            var r = d.Recovery;
            d.Recovery = null;
            r?.Dispose();
            StartRecovery(d, d.ActiveAddr!);
            return;
        }
        StopSessions(d);
        d.RestartDelayMs = 1000;
        d.StartFails = 0;
        d.HasFrame = false;
        EnsureThumb(d);
        if (d.HqRefs > 0) EnsureHq(d);
    }

    public void RestartAll() { foreach (var d in byId.Values.Where(x => !x.Pending && x.ActiveAddr != null).ToList()) RestartSessions(d); }

    public void AcquireHq(PhoneDevice d)
    {
        ClearBoost(d); // màn hình lớn có luồng nét riêng
        d.HqRefs++;
        d.HqFails = 0;
        EnsureHq(d);
        if (d.HqRefs == 1) SyncThumbMode(d); // luồng lưới chuyển sang chỉ điều khiển
        Changed(d);
    }

    public void ReleaseHq(PhoneDevice d)
    {
        d.HqRefs = Math.Max(0, d.HqRefs - 1);
        if (d.HqRefs == 0 && d.Hq != null) { var h = d.Hq; d.Hq = null; h.Dispose(); }
        if (d.HqRefs == 0) { TrimHqDecoders(d); SyncThumbMode(d); } // đóng màn hình lớn → ô lưới có hình lại
        Changed(d);
    }

    public void SetPaused(IEnumerable<string> ids, bool paused, out int changed)
    {
        changed = 0;
        foreach (var id in ids)
        {
            if (!byId.TryGetValue(id, out var d) || d.Pending) continue;
            var m = Store.Meta(id);
            if (m.Paused == paused) continue;
            m.Paused = paused;
            changed++;
            if (d.ActiveAddr != null) SyncThumbMode(d);
            Changed(d);
        }
        Store.Save();
    }

    /// <summary>Chế độ chỉ hiển thị: ids = danh sách máy hiển thị; null = bình thường.</summary>
    public void SetSolo(IReadOnlyCollection<string>? ids)
    {
        Store.State.Solo = ids is { Count: > 0 } ? ids.Distinct().ToList() : null;
        Store.Save();
        foreach (var d in byId.Values.Where(x => !x.Pending && x.ActiveAddr != null).ToList()) SyncThumbMode(d);
        foreach (var d in byId.Values) d.Changed();
        ListChanged?.Invoke();
    }

    public void RemoveOffline()
    {
        foreach (var d in byId.Values.Where(x => x.ActiveAddr == null && !x.Pending).ToList())
        {
            StopSessions(d);
            hqRecent.Remove(d);
            Remove(d);
            d.DisposeDecoders();
        }
    }

    // ---------- theo dõi "lỡ keyframe" (đóng phóng to, cuộn tới, bỏ tạm dừng) ----------
    internal void StartWatch(PhoneDevice d)
    {
        d.Watching = true; d.WatchSince = Environment.TickCount64; d.WatchFrames = d.Frames?.Frames ?? 0; d.WatchKf = false; d.WatchResets = 0;
    }

    /// <summary>Gọi mỗi giây: ô đang xem mà không vẽ được khung nào → xin keyframe; vẫn không → dựng lại bộ giải mã.</summary>
    public void WatchTick()
    {
        long now = Environment.TickCount64;
        foreach (var d in byId.Values)
        {
            if (!d.Watching) continue;
            if (!d.Visible || !PhoneDevice.Live || d.Zoomed || d.Paused || d.Pending || d.Thumb is not { Options.Video: true }) { d.Watching = false; continue; }
            if (!d.IsOnline) { d.WatchSince = now; d.WatchKf = false; continue; }
            if ((d.Frames?.Frames ?? 0) > d.WatchFrames) { d.Watching = false; continue; }
            var age = now - d.WatchSince;
            if (age > 6000)
            {
                if (d.WatchResets >= 3) { d.Watching = false; continue; }
                d.ThumbDecoder?.Resume();
                d.Thumb?.RequestKeyFrame();
                d.WatchSince = now; d.WatchKf = true; d.WatchResets++;
            }
            else if (age > 2500 && !d.WatchKf) { d.Thumb?.RequestKeyFrame(); d.WatchKf = true; }
        }
    }

    /// <summary>Ô vào/ra vùng nhìn thấy (chỉ giải mã ô đang thấy).</summary>
    public void SetVisible(PhoneDevice d, bool visible)
    {
        if (d.Visible == visible) return;
        d.Visible = visible;
        if (visible) { d.ThumbDecoder?.Resume(); d.Thumb?.RequestKeyFrame(); StartWatch(d); }
    }

    public void SetLive(bool live)
    {
        PhoneDevice.Live = live;
        foreach (var d in byId.Values)
        {
            if (live && d.Visible) { d.ThumbDecoder?.Resume(); d.Thumb?.RequestKeyFrame(); StartWatch(d); }
            d.Changed();
        }
    }

    // ---------- thông tin pin / IP / màn hình ----------
    void RefreshAllInfo() { foreach (var d in byId.Values.Where(x => x.ActiveAddr != null && !x.Pending).ToList()) RefreshInfo(d); }

    public void RefreshInfo(PhoneDevice d)
    {
        if (Interlocked.Exchange(ref d.InfoBusy, 1) == 1) return;
        var addr = d.ActiveAddr;
        if (addr == null || IsRecovery(d)) { d.InfoBusy = 0; return; } // recovery không có dumpsys
        _ = Task.Run(async () =>
        {
            try
            {
                string o;
                using (await Slot.TakeAsync(infoLimiter, 3000, cts.Token))
                    o = await AdbClient.ShellAsync(addr, "dumpsys battery | grep -E '^  (level|AC powered|USB powered|Wireless powered|temperature):'; ip -f inet addr show wlan0 2>/dev/null | grep -m1 inet; dumpsys power | grep -m1 -E 'mWakefulness='", 10000, cts.Token);
                string? M(string re) { var m = Regex.Match(o, re); return m.Success ? m.Groups[1].Value : null; }
                var level = M(@"level:\s*(\d+)"); var temp = M(@"temperature:\s*(-?\d+)"); var wake = M(@"mWakefulness=(\w+)");
                await ui.InvokeAsync(() =>
                {
                    using var _op = StallWatch.Op("cập nhật pin / IP");
                    var before = (d.Battery, d.Charging, d.Ip, d.ScreenOn);
                    var tempBefore = d.Temp;
                    d.Battery = level != null ? int.Parse(level) : null;
                    d.Temp = temp != null && int.Parse(temp) > 0 ? int.Parse(temp) / 10.0 : null;
                    d.Charging = Regex.IsMatch(o, @"(AC|USB|Wireless) powered:\s*true");
                    d.Ip = M(@"inet\s+(\d+\.\d+\.\d+\.\d+)") ?? "";
                    // IP đổi (DHCP): cập nhật địa chỉ xwdb đã nhớ
                    if (d.Ip != "" && Store.State.Devices.TryGetValue(d.Id, out var mx) && mx.Xwdb != null && mx.Xwdb != d.Ip + ":15555") { mx.Xwdb = d.Ip + ":15555"; Store.Save(); }
                    d.ScreenOn = wake != null ? wake == "Awake" : null;
                    // hỏi mỗi 20 giây/máy nhưng thường không có gì đổi: 100 máy × vẽ lại cả ô + dựng lại danh sách là việc thừa trên
                    // luồng giao diện → chỉ báo khi thật sự đổi
                    if (before != (d.Battery, d.Charging, d.Ip, d.ScreenOn)) Changed(d);
                    else if (tempBefore != d.Temp) d.TempChanged();
                });
            }
            catch { }
            finally { d.InfoBusy = 0; }
        });
    }

    // ---------- WiFi ----------
    async Task AutoReconnectWifiAsync()
    {
        // hàm này được gọi mỗi 20 giây; nhiều máy đã tắt thì một lượt có thể lâu hơn thế → không chạy chồng lượt mới lên lượt cũ
        // (trước đây lượt mới thử lại đúng những địa chỉ lượt cũ còn đang chờ, tiến trình adb.exe dồn lại)
        if (!Store.Settings.AutoReconnectWifi || stopping || SingleAddr != null || wifiBusy) return;
        wifiBusy = true;
        try { await AutoReconnectWifiCoreAsync(); }
        catch { /* lượt sau thử lại */ }
        finally { wifiBusy = false; }
    }

    bool wifiBusy;

    /// <summary>Cổng TCP có mở không (rẻ: không sinh tiến trình adb.exe).</summary>
    static async Task<bool> PortOpenAsync(string host, int port, int timeoutMs, CancellationToken ct = default)
    {
        try
        {
            using var c = new System.Net.Sockets.TcpClient();
            using var t = CancellationTokenSource.CreateLinkedTokenSource(ct);
            t.CancelAfter(timeoutMs);
            await c.ConnectAsync(host, port, t.Token).ConfigureAwait(false);
            return true;
        }
        catch { return false; }
    }

    static bool TryParseHostPort(string addr, out string host, out int port)
    {
        host = ""; port = 5555;
        if (string.IsNullOrWhiteSpace(addr)) return false;
        var clean = addr.Split("@t")[0].Trim();
        int colon = clean.LastIndexOf(':');
        if (colon <= 0 || colon >= clean.Length - 1) return false;
        host = clean[..colon].Trim();
        return host.Length > 0 && int.TryParse(clean[(colon + 1)..], out port) && port is > 0 and < 65536;
    }

    /// <summary>Lọc & bỏ trùng danh sách IP WiFi cần tự nối lại (bỏ IP đã có đường USB/WiFi đang chạy để tránh bản ghi DHCP cũ spam).</summary>
    public static List<string> SelectWifiReconnectTargets(
        IEnumerable<KeyValuePair<string, DeviceMeta>> devices,
        IReadOnlyDictionary<string, PhoneDevice> activeById,
        IReadOnlyDictionary<string, string> currentSerialStates,
        IReadOnlyDictionary<string, (int Fails, long NextAt)> backoff,
        long nowMs)
    {
        var usbIps = activeById.Values.Where(d => d.HasUsb && d.Ip != "").Select(d => d.Ip).ToHashSet(StringComparer.OrdinalIgnoreCase);
        var connectedWifiIps = currentSerialStates.Keys.Where(AdbClient.IsWifiSerial).Select(a => a.Split(':')[0]).ToHashSet(StringComparer.OrdinalIgnoreCase);
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var targets = new List<string>();
        foreach (var (id, meta) in devices)
        {
            if (string.IsNullOrEmpty(meta.Wifi) || currentSerialStates.ContainsKey(meta.Wifi)) continue;
            bool preferWifi = activeById.TryGetValue(id, out var d) && d.ActiveAddr != null && meta.Prefer == "wifi" && !d.HasWifi;
            // chỉ tự nối lại khi máy đang không có kết nối nào (tránh làm phiền khi đã có USB) — trừ máy người dùng đã chọn dùng WiFi
            if (d is { ActiveAddr: not null } && !preferWifi) continue;
            // bản ghi cũ nhớ trùng IP DHCP của máy khác đang online sẵn (USB hoặc WiFi): bỏ qua để không spam adb connect
            if (!preferWifi && TryParseHostPort(meta.Wifi, out var host, out _) && (usbIps.Contains(host) || connectedWifiIps.Contains(host))) continue;
            if (backoff.TryGetValue(meta.Wifi, out var b) && nowMs < b.NextAt) continue;
            if (seen.Add(meta.Wifi)) targets.Add(meta.Wifi);
        }
        return targets;
    }

    async Task AutoReconnectWifiCoreAsync()
    {
        var targets = SelectWifiReconnectTargets(Store.State.Devices, byId, serialStates, wifiBackoff, Environment.TickCount64);
        if (targets.Count == 0) return;

        // 1) Thử cổng TCP (500ms) trước: máy đã tắt / đổi IP bị bỏ qua ngay mà KHÔNG gọi adb.exe connect
        // (Windows adb server giữ Winsock SYN ~21s/lệnh và dễ nghẽn cứng cổng 5037 khi nhiều IP chết chồng lên nhau).
        var reachable = new System.Collections.Concurrent.ConcurrentBag<string>();
        var unreachable = new System.Collections.Concurrent.ConcurrentBag<string>();
        using (var probe = new SemaphoreSlim(32))
        {
            await Task.WhenAll(targets.Select(async t =>
            {
                if (stopping || cts.IsCancellationRequested) return;
                try { await probe.WaitAsync(cts.Token); }
                catch (OperationCanceledException) { return; }
                try
                {
                    if (stopping || cts.IsCancellationRequested) return;
                    bool open = TryParseHostPort(t, out var host, out var port)
                        && (!System.Net.IPAddress.TryParse(host, out _) || await PortOpenAsync(host, port, 500, cts.Token));
                    if (open) reachable.Add(t); else unreachable.Add(t);
                }
                finally { probe.Release(); }
            }));
        }
        if (stopping || cts.IsCancellationRequested) return;
        if (!unreachable.IsEmpty)
        {
            await ui.InvokeAsync(() =>
            {
                long ts = Environment.TickCount64;
                foreach (var t in unreachable)
                {
                    int fails = wifiBackoff.TryGetValue(t, out var old) ? old.Fails + 1 : 1;
                    wifiBackoff[t] = (fails, ts + Math.Min(20_000L << Math.Min(fails, 5), 600_000));
                }
            });
        }
        if (reachable.IsEmpty) return;

        // 2) Chỉ gọi adb.exe connect cho IP mở cổng thật, giới hạn 4 lệnh song song và huỷ ngay khi thoát/đổi chế độ.
        using var lim = new SemaphoreSlim(4);
        await Task.WhenAll(reachable.Select(async t =>
        {
            if (stopping || cts.IsCancellationRequested) return;
            try { await lim.WaitAsync(cts.Token); }
            catch (OperationCanceledException) { return; }
            try
            {
                if (stopping || cts.IsCancellationRequested) return;
                var r = await AdbClient.RunAsync(["connect", t], 6000, cts.Token);
                if (stopping || cts.IsCancellationRequested) return;
                bool ok = r.Out.Contains("connected to", StringComparison.OrdinalIgnoreCase) && !r.Out.Contains("unable", StringComparison.OrdinalIgnoreCase);
                await ui.InvokeAsync(() =>
                {
                    if (ok) { wifiBackoff.Remove(t); return; }
                    int fails = wifiBackoff.TryGetValue(t, out var old) ? old.Fails + 1 : 1;
                    wifiBackoff[t] = (fails, Environment.TickCount64 + Math.Min(20_000L << Math.Min(fails, 5), 600_000));
                });
            }
            finally { lim.Release(); }
        }));
    }

    readonly Dictionary<string, (int Fails, long NextAt)> wifiBackoff = [];
    readonly Dictionary<string, (int Fails, long NextAt)> lanBackoff = []; // riêng cho LanDiscoverAsync (cổng đã quét thấy mở)

    // ---------- chẩn đoán ----------
    public sealed record DiagRow(string Addr, string State, string Tid, string Tile, bool Ok, string Note);
    public (int AdbConnections, int DeviceConnections, int Tiles, int DupSerials, List<DiagRow> Rows) Diagnostics()
    {
        var rows = new List<DiagRow>();
        foreach (var x in lastTrack)
        {
            serialToId.TryGetValue(x.Addr, out var id);
            var d = id != null ? byId.GetValueOrDefault(id) : byId.GetValueOrDefault("pending:" + x.Addr);
            var ok = x.State == "device" && d is { IsOnline: true };
            var note = probing.Contains(x.Addr) ? "Đang đọc thông tin…" : probeErrors.GetValueOrDefault(x.Addr) ?? (d != null ? (d.IsOnline ? d.Status : d.Error != "" ? d.Error : d.Status) : "Chưa có ô");
            rows.Add(new DiagRow(x.Addr, x.State, x.TransportId, d is { Pending: false } ? "#" + d.Num.ToString("00") : "—", ok, note));
        }
        int dup = lastTrack.Count - lastTrack.Select(x => x.Serial).Distinct().Count();
        return (rows.Count, rows.Count(r => r.State == "device"), byId.Count, dup, rows);
    }

    public void ResetStartLimiter() => startLimiter = new SemaphoreSlim(Math.Max(1, Store.Settings.MaxParallelStart));

    public void Dispose()
    {
        stopping = true;
        infoTimer?.Stop(); wifiTimer?.Stop();
        cts.Cancel();
        AdbClient.CancelAllRunningProcs();
        foreach (var d in byId.Values) { StopSessions(d); d.Recovery?.Dispose(); }
    }
}
