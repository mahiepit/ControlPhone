using System.Buffers.Binary;
using System.Collections.Concurrent;
using System.IO;
using System.Net.Sockets;
using System.Text;
using System.Threading.Channels;
using ControlPhone.Adb;

namespace ControlPhone.Scrcpy;

public sealed class ScrcpyOptions
{
    public int MaxSize { get; init; } = 480;
    public int BitRate { get; init; } = 600_000;
    public int MaxFps { get; init; } = 15;
    public bool PowerOn { get; init; } = true;
    public bool StayAwake { get; init; }
    /// <summary>false = phiên "chỉ điều khiển" (không mã hoá/gửi hình): máy tạm dừng xem / đang phóng to.</summary>
    public bool Video { get; init; } = true;
    /// <summary>Bộ mã hoá trên điện thoại do người gọi chỉ định (null = tự chọn, xem <see cref="PreferHardware"/>).</summary>
    public string? Encoder { get; init; }
    /// <summary>
    /// Encoder = null: đọc danh sách encoder của máy (scrcpy list_encoders, 1 lần/máy) và chọn bộ mã hoá H.264 PHẦN CỨNG
    /// (bỏ c2.android.* / OMX.google.* — phần mềm). Không tìm được thì để máy dùng bộ mã hoá mặc định.
    /// </summary>
    public bool PreferHardware { get; init; } = true;
    /// <summary>
    /// Gửi video_codec_options (lặp khung thưa khi màn hình đứng yên). Tắt cho máy mà bộ mã hoá chết vì nó (S20+ Exynos 990:
    /// "stack corruption detected" khi có repeat-previous-frame-after).
    /// </summary>
    public bool CodecOptions { get; init; } = true;
}

/// <summary>
/// Một phiên scrcpy-server trên thiết bị: 1 socket video (H.264) + 1 socket điều khiển.
/// Gói video được đọc trên một luồng riêng và đẩy qua <see cref="Packet"/> ngay trên luồng đó
/// (bộ giải mã chạy luôn trên luồng này → mỗi máy giải mã song song, không chặn giao diện).
/// </summary>
public sealed class ScrcpySession : IDisposable
{
    const string ServerVersion = "5.0";
    const string ServerRemote = "/data/local/tmp/controlphone-server.jar";
    static readonly string ServerLocal = Path.Combine(AppContext.BaseDirectory, "scrcpy-server");
    static readonly long ServerSize = File.Exists(ServerLocal) ? new FileInfo(ServerLocal).Length : 0;
    static readonly ConcurrentDictionary<string, Task> Pushes = new();

    public string Addr { get; }
    public ScrcpyOptions Options { get; }
    public int Width { get; private set; }
    public int Height { get; private set; }
    public string DeviceName { get; private set; } = "";
    public bool Running { get; private set; }
    public bool Closed { get; private set; }
    /// <summary>Đã từng chạy được (kết nối xong). Chưa từng chạy mà đóng = lỗi khởi động, do <see cref="StartAsync"/> báo.</summary>
    public bool Started => started;
    volatile bool started;
    /// <summary>Do app tự đóng (không phải máy / server tự ngắt).</summary>
    public bool Disposed => disposed;
    public long BytesReceived, PacketsReceived, KeepAlives;
    /// <summary>Mốc thời gian (µs, tính từ khung đầu tiên) của gói video vừa nhận — để đo độ trễ / giật của luồng.</summary>
    public long LastPtsUs;

    /// <summary>(isConfig, isKey, data) — gọi trên luồng đọc video.</summary>
    public event Action<bool, bool, byte[]>? Packet;
    public event Action<int, int>? SizeChanged;
    public event Action<string>? ClipboardReceived;
    public event Action<string>? Ended;

    Socket? shellSock, videoSock, controlSock;
    NetworkStream? control;
    readonly Queue<string> logTail = new();
    long lastResetAt, lastIo;

    // Giữ đường USB luôn có dữ liệu: màn hình đứng yên thì luồng hình gần như im lặng, một số box/hub
    // (vd. ROM adb 18D1:4EE7) để yên vài giây là rơi vào tiết kiệm điện rồi rớt CẢ hub. Cứ ~1 giây không có
    // gì đi/về thì gửi 1 tin "gõ chuỗi rỗng" (server bỏ qua; adb trả OKAY → có lưu lượng cả 2 chiều).
    static readonly ConcurrentDictionary<ScrcpySession, byte> Live = new();
    static readonly byte[] KeepAliveMsg = ControlMessages.Text("");
    static readonly Timer KeepAliveTimer = new(_ =>
    {
        long now = Environment.TickCount64;
        foreach (var s in Live.Keys)
            if (s.Running && now - Interlocked.Read(ref s.lastIo) >= 900 && s.Send(KeepAliveMsg)) Interlocked.Increment(ref s.KeepAlives);
    }, null, 1000, 1000);

    public ScrcpySession(string addr, ScrcpyOptions opts)
    {
        Addr = addr;
        Options = opts;
    }

    /// <summary>Đẩy scrcpy-server lên máy (1 lần mỗi máy, bỏ qua nếu đã đúng kích thước).</summary>
    static Task EnsureServerPushedAsync(string addr) => Pushes.GetOrAdd(addr, a => Task.Run(async () =>
    {
        long size = -1;
        try
        {
            // chỉ xoá bản sao của từng phiên cũ (controlphone-<scid 8 ký tự>.jar). KHÔNG dùng controlphone-*.jar: mẫu đó
            // xoá luôn controlphone-server.jar → mỗi lần thử lại đều push lại, và có thể xoá đúng lúc phiên khác đang chép nó
            var o = await AdbClient.ShellAsync(a, $"rm -f /data/local/tmp/controlphone-????????.jar; stat -c %s {ServerRemote} 2>/dev/null", 8000);
            long.TryParse(o.Trim(), out size);
        }
        catch { /* bỏ qua */ }
        if (size == ServerSize) return;
        var r = await AdbClient.RunAsync([.. AdbClient.Sel(a), "push", ServerLocal, ServerRemote], 60000);
        if (r.Code != 0) { Pushes.TryRemove(a, out _); throw new IOException("Không push được scrcpy-server: " + r.Out); }
    }));

    public static void ForgetPushed(string addr) => Pushes.TryRemove(addr, out _);

    // bộ mã hoá phần cứng đã chọn cho từng máy (theo serial USB)
    static readonly ConcurrentDictionary<string, Task<string?>> HwEncoders = new();

    /// <summary>Bộ mã hoá H.264 phần cứng của máy (đọc bằng scrcpy list_encoders, nhớ trong phiên chạy app). null = không rõ.</summary>
    public static Task<string?> HardwareEncoderAsync(string addr) => HwEncoders.GetOrAdd(AdbClient.SplitAddr(addr).Serial, key => Task.Run(async () =>
    {
        try
        {
            await EnsureServerPushedAsync(addr).ConfigureAwait(false);
            // cleanup=false: không để server tự xoá tệp jar dùng chung
            var o = await AdbClient.ShellAsync(addr, $"CLASSPATH={ServerRemote} app_process / com.genymobile.scrcpy.Server {ServerVersion} list_encoders=true cleanup=false log_level=info 2>&1", 15000).ConfigureAwait(false);
            if (FirstH264Encoder(o) is { } first) DefaultEncoders[key] = first;
            return PickHardwareEncoder(o);
        }
        catch { HwEncoders.TryRemove(key, out _); return null; } // lỗi tạm thời: lần sau đọc lại
    }));

    /// <summary>Chọn bộ mã hoá H.264 phần cứng từ đầu ra list_encoders; bỏ bộ mã hoá phần mềm c2.android.* / OMX.google.*.</summary>
    public static string? PickHardwareEncoder(string listing)
    {
        string? fallback = null;
        foreach (var line in listing.Split('\n'))
        {
            var m = System.Text.RegularExpressions.Regex.Match(line, @"--video-codec=h264\s+--video-encoder=(\S+)\s*(?:\((\w+)\))?");
            if (!m.Success) continue;
            var name = m.Groups[1].Value;
            if (IsSoftwareEncoder(name)) continue;
            if (m.Groups[2].Value == "hw") return name;
            fallback ??= name; // không ghi rõ (hw) nhưng cũng không phải bộ mã hoá phần mềm của Android
        }
        return fallback;
    }

    // bộ mã hoá H.264 mặc định của máy (dòng h264 đầu tiên — scrcpy-server tự dùng nó khi không có video_encoder=)
    static readonly ConcurrentDictionary<string, string> DefaultEncoders = new();

    public static string? FirstH264Encoder(string listing) =>
        System.Text.RegularExpressions.Regex.Match(listing, @"--video-codec=h264\s+--video-encoder=(\S+)") is { Success: true } m ? m.Groups[1].Value : null;

    /// <summary>
    /// Giới hạn độ dài dòng lệnh của scrcpy-server. Samsung (đã gặp: S20+ SM-G985F, Android 13) chép /proc/self/cmdline vào
    /// một bộ đệm ~256 byte trên stack trong ACodec::reconfigEncoder4OtherApps khi bộ mã hoá khởi động → dòng lệnh dài hơn
    /// là "stack corruption detected" + server chết → máy không bao giờ lên hình (scrcpy gốc chỉ truyền tham số khác mặc định
    /// nên ngắn hơn và chạy được). Dài quá thì bỏ dần tham số ít quan trọng.
    /// </summary>
    public const int CmdlineBudget = 240;
    const string CmdlinePrefix = "app_process / com.genymobile.scrcpy.Server ";

    /// <summary>Tham số server, đã rút gọn cho vừa <see cref="CmdlineBudget"/>. encoder = null nếu bị bỏ (dùng mặc định của máy).</summary>
    public static (List<string> Args, string? Encoder) BuildArgs(ScrcpyOptions o, string scid, string? enc, string? defaultEnc)
    {
        // khung I thưa (20 giây); màn hình đứng yên: chỉ lặp lại khung cũ ~1 lần/giây (mặc định scrcpy 10 lần/giây),
        // màn hình đổi thì vẫn gửi đủ fps. Cần hình ngay thì gửi RESET_VIDEO.
        var codecOpts = o.Video && o.CodecOptions ? new List<string> { "i-frame-interval:int=20", "repeat-previous-frame-after:long=1000000" } : [];
        bool logLevel = true, encArg = o.Video && enc != null;
        List<string> Build()
        {
            // chỉ truyền tham số khác mặc định của scrcpy-server (video_codec=h264, control=true, cleanup=true,
            // downsize_on_error=true, stay_awake=false là mặc định)
            List<string> a = [ServerVersion, $"scid={scid}", "audio=false"];
            if (o.Video)
            {
                a.AddRange([$"max_size={o.MaxSize}", $"video_bit_rate={o.BitRate}", $"max_fps={o.MaxFps}"]);
                if (encArg) a.Add($"video_encoder={enc}");
            }
            else a.AddRange(["video=false", "send_device_meta=false"]);
            a.AddRange(["tunnel_forward=true", "clipboard_autosync=false"]);
            if (!o.PowerOn) a.Add("power_on=false");
            if (o.StayAwake) a.Add("stay_awake=true");
            if (logLevel) a.Add("log_level=info");
            if (codecOpts.Count > 0) a.Add("video_codec_options=" + string.Join(',', codecOpts));
            return a;
        }
        bool Fits() => CmdlinePrefix.Length + string.Join(' ', Build()).Length + 1 <= CmdlineBudget;
        // bỏ dần, ít quan trọng trước: khung I thưa → log_level → video_encoder trùng mặc định → lặp khung thưa → video_encoder
        if (!Fits()) codecOpts.Remove("i-frame-interval:int=20");
        if (!Fits()) logLevel = false;
        if (!Fits() && encArg && enc == defaultEnc) encArg = false;
        if (!Fits()) codecOpts.Clear();
        if (!Fits() && encArg) { encArg = false; enc = null; }
        return (Build(), o.Video ? enc : null);
    }

    public static bool IsSoftwareEncoder(string name) =>
        name.StartsWith("c2.android.", StringComparison.OrdinalIgnoreCase) || name.StartsWith("OMX.google.", StringComparison.OrdinalIgnoreCase);

    /// <summary>Bộ mã hoá thực sự đã dùng cho phiên này (null = mặc định của máy).</summary>
    public string? UsedEncoder { get; private set; }

    /// <summary>Dòng lệnh đã chạy + toàn bộ đầu ra gần nhất của scrcpy-server (tối đa 30 dòng) — để ghi nhật ký khi lỗi.</summary>
    public string LogText { get { lock (logTail) return $"$ {commandLine}\n{string.Join("\n", logTail)}"; } }
    string commandLine = "";

    /// <param name="onLaunched">gọi ngay khi server đã được chạy trên máy (trước khi chờ server mở kết nối)</param>
    public async Task StartAsync(CancellationToken ct = default, Action? onLaunched = null)
    {
        try { await StartCoreAsync(ct, onLaunched).ConfigureAwait(false); }
        catch (Exception e)
        {
            // phiên có thể đã bị đóng TRƯỚC khi các kết nối này kịp mở (phóng to rồi đóng ngay, đổi USB↔WiFi…): Close() không thấy
            // chúng nên phải đóng ở đây, không thì scrcpy-server cứ chạy tiếp trên điện thoại
            CloseSockets();
            if (disposed && e is not OperationCanceledException) throw new ObjectDisposedException("session"); // tự mình đóng, không phải lỗi của máy
            throw;
        }
    }

    async Task StartCoreAsync(CancellationToken ct, Action? onLaunched)
    {
        await EnsureServerPushedAsync(Addr).ConfigureAwait(false);
        if (Closed) throw new ObjectDisposedException("session");
        var scid = Random.Shared.Next(0, int.MaxValue).ToString("x8");
        var o = Options;
        string? enc = o.Encoder;
        if (enc == null && o.Video && o.PreferHardware) enc = await HardwareEncoderAsync(Addr).ConfigureAwait(false);
        if (Closed) throw new ObjectDisposedException("session");
        var (args, usedEnc) = BuildArgs(o, scid, enc, DefaultEncoders.GetValueOrDefault(AdbClient.SplitAddr(Addr).Serial));
        UsedEncoder = usedEnc;
        // scrcpy-server tự xoá file jar khi chạy (cleanup) → mỗi phiên dùng một bản sao riêng
        var jar = $"/data/local/tmp/controlphone-{scid}.jar";
        var cmd = $"cp {ServerRemote} {jar} && CLASSPATH={jar} app_process / com.genymobile.scrcpy.Server {string.Join(' ', args)}";
        commandLine = cmd;
        // adb server dùng chung có lúc rất chậm (nhiều chương trình cùng dùng) → chờ tới 30 giây thay vì báo lỗi rồi thử lại
        shellSock = await AdbClient.OpenServiceAsync(Addr, "shell:" + cmd, 30000, ct).ConfigureAwait(false);
        onLaunched?.Invoke();
        _ = ReadShellLogAsync();

        var socketName = "localabstract:scrcpy_" + scid;
        // socket đầu tiên: thử lại tới khi server sẵn sàng (byte "dummy" đầu tiên)
        // tối đa 1 phút: server chạy mà không bao giờ trả lời thì mỗi lượt chờ mất 3 giây, 100 lượt là máy đứng im hơn 5 phút không báo gì
        Socket? first = null;
        long giveUpAt = Environment.TickCount64 + 60_000;
        for (int i = 0; i < 100 && !Closed && first == null && Environment.TickCount64 < giveUpAt; i++)
        {
            try
            {
                var s = await AdbClient.OpenServiceAsync(Addr, socketName, 4000, ct).ConfigureAwait(false);
                var one = new byte[1];
                int n = 0;
                // chờ bất đồng bộ (Receive chặn hẳn 1 luồng nền tới 3 giây/máy) — xem ReadShellLogAsync
                using (var wait = CancellationTokenSource.CreateLinkedTokenSource(ct))
                {
                    wait.CancelAfter(3000);
                    try { n = await s.ReceiveAsync(one.AsMemory(), SocketFlags.None, wait.Token).ConfigureAwait(false); }
                    catch (SocketException) { }
                    catch (OperationCanceledException) when (!ct.IsCancellationRequested) { }
                }
                if (n == 1) { first = s; break; }
                s.Dispose();
            }
            catch (Exception) when (!ct.IsCancellationRequested) { /* chưa sẵn sàng */ }
            await Task.Delay(i < 20 ? 100 : 250, ct).ConfigureAwait(false);
        }
        if (first == null)
        {
            string tail;
            lock (logTail) tail = string.Join(" | ", logTail.TakeLast(3));
            bool exited = serverExited;
            Close("không kết nối được video");
            if (ct.IsCancellationRequested) throw new OperationCanceledException(ct);
            // 2 trường hợp khác hẳn nhau khi chẩn đoán: server chết ngay, hay vẫn chạy mà không mở socket
            throw new IOException((exited ? "scrcpy-server đã thoát trước khi mở kết nối" : "scrcpy-server không mở kết nối (vẫn chạy nhưng không phản hồi)")
                                  + (tail.Length > 0 ? ": " + tail : ""));
        }
        if (!o.Video)
        {
            // không có hình: socket đầu tiên chính là socket điều khiển; toạ độ chạm = toạ độ thật của màn hình
            controlSock = first;
            control = new NetworkStream(controlSock, ownsSocket: false);
            await RefreshScreenSizeAsync().ConfigureAwait(false);
            MarkRunning();
            _ = Task.Run(WriterLoop);
            new Thread(ControlLoop) { IsBackground = true, Name = "control " + Addr }.Start();
            return;
        }
        videoSock = first;
        controlSock = await AdbClient.OpenServiceAsync(Addr, socketName, 8000, ct).ConfigureAwait(false);
        control = new NetworkStream(controlSock, ownsSocket: false);
        MarkRunning();
        _ = Task.Run(WriterLoop);
        new Thread(VideoLoop) { IsBackground = true, Name = "video " + Addr, Priority = ThreadPriority.AboveNormal }.Start();
        new Thread(ControlLoop) { IsBackground = true, Name = "control " + Addr }.Start();
    }

    /// <summary>
    /// Phiên bắt đầu chạy — trừ khi nó đã bị đóng trong lúc đang mở kết nối (phóng to rồi đóng ngay, đổi USB↔WiFi…): khi đó
    /// Close() đã chạy xong từ trước, không còn ai đóng các socket vừa mở → tự đóng ở đây, không để sót phiên "ma".
    /// </summary>
    void MarkRunning()
    {
        // đánh dấu TRƯỚC khi xem đã bị đóng chưa: Close() chạy xen vào đúng lúc này thì ít nhất một trong hai bên thấy được bên kia
        Running = true;
        started = true;
        Live[this] = 0;
        if (Volatile.Read(ref closedFlag) == 0) return;
        started = false;
        Running = false;
        Live.TryRemove(this, out _);
        throw new IOException("scrcpy-server đã thoát trước khi mở kết nối"); // StartAsync đóng các socket
    }

    void CloseSockets() { foreach (var s in new[] { videoSock, controlSock, shellSock }) { try { s?.Dispose(); } catch { } } }

    /// <summary>Kích thước màn hình hiện tại (đã tính xoay) — dùng cho phiên chỉ điều khiển.</summary>
    public async Task RefreshScreenSizeAsync()
    {
        try
        {
            var o = await AdbClient.ShellAsync(Addr, "dumpsys window displays | grep -m1 -oE 'cur=[0-9]+x[0-9]+'; wm size", 8000).ConfigureAwait(false);
            var m = System.Text.RegularExpressions.Regex.Match(o, @"cur=(\d+)x(\d+)");
            if (!m.Success) m = System.Text.RegularExpressions.Regex.Match(o, @"Override size:\s*(\d+)x(\d+)");
            if (!m.Success) m = System.Text.RegularExpressions.Regex.Match(o, @"Physical size:\s*(\d+)x(\d+)");
            if (m.Success) { Width = int.Parse(m.Groups[1].Value); Height = int.Parse(m.Groups[2].Value); }
        }
        catch { /* giữ kích thước cũ */ }
        if (Width == 0) { Width = 1080; Height = 2220; }
    }

    /// <summary>
    /// Đọc đầu ra của server suốt phiên. PHẢI bất đồng bộ: trước đây mỗi máy chiếm hẳn 1 luồng của ThreadPool chỉ để ngồi chờ. Vượt số
    /// luồng CPU thì ThreadPool cấp thêm luồng rất chậm, nên lúc mở app các máy phải xếp hàng (đo với 60 máy giả lập, CPU 22 luồng: máy
    /// cuối online sau 21 giây, nay 1,2 giây; ThreadPool 81 luồng, nay 23).
    /// </summary>
    async Task ReadShellLogAsync()
    {
        try
        {
            using var s = new NetworkStream(shellSock!, ownsSocket: false);
            using var r = new StreamReader(s, Encoding.UTF8);
            while (await r.ReadLineAsync().ConfigureAwait(false) is { } line)
            {
                lock (logTail) { logTail.Enqueue(line); while (logTail.Count > 30) logTail.Dequeue(); }
            }
        }
        catch { /* đóng */ }
        serverExited = true;
        Close("server đã thoát");
    }
    volatile bool serverExited;

    static void ReadExact(Stream s, Span<byte> buf)
    {
        while (buf.Length > 0)
        {
            int n = s.Read(buf);
            if (n == 0) throw new EndOfStreamException();
            buf = buf[n..];
        }
    }

    void VideoLoop()
    {
        try
        {
            using var s = new BufferedStream(new NetworkStream(videoSock!, ownsSocket: false), 256 * 1024);
            Span<byte> head = stackalloc byte[64];
            ReadExact(s, head);
            DeviceName = Encoding.UTF8.GetString(head).Split('\0')[0];
            ReadExact(s, head[..4]);
            uint codec = BinaryPrimitives.ReadUInt32BigEndian(head);
            if (codec is 0 or 1) { Close("thiết bị từ chối luồng video"); return; }
            Span<byte> h12 = stackalloc byte[12];
            while (!Closed)
            {
                ReadExact(s, h12);
                uint hi = BinaryPrimitives.ReadUInt32BigEndian(h12);
                if ((hi & 0x80000000) != 0)
                {
                    // session meta: kích thước khung hình mới (xoay màn hình, reset...)
                    Width = (int)BinaryPrimitives.ReadUInt32BigEndian(h12[4..]);
                    Height = (int)BinaryPrimitives.ReadUInt32BigEndian(h12[8..]);
                    SizeChanged?.Invoke(Width, Height);
                    continue;
                }
                int size = (int)BinaryPrimitives.ReadUInt32BigEndian(h12[8..]);
                var data = new byte[size];
                ReadExact(s, data);
                Interlocked.Add(ref BytesReceived, size + 12);
                Interlocked.Increment(ref PacketsReceived);
                Interlocked.Exchange(ref lastIo, Environment.TickCount64);
                LastPtsUs = (long)(BinaryPrimitives.ReadUInt64BigEndian(h12) & 0x3FFF_FFFF_FFFF_FFFF);
                Packet?.Invoke((hi & 0x40000000) != 0, (hi & 0x20000000) != 0, data);
            }
        }
        catch (Exception) { /* đóng */ }
        Close("video đóng");
    }

    void ControlLoop()
    {
        try
        {
            using var s = new BufferedStream(new NetworkStream(controlSock!, ownsSocket: false));
            Span<byte> h = stackalloc byte[8];
            while (!Closed)
            {
                int type = s.ReadByte();
                if (type < 0) break;
                if (type == 0) // clipboard
                {
                    ReadExact(s, h[..4]);
                    var buf = new byte[BinaryPrimitives.ReadUInt32BigEndian(h)];
                    ReadExact(s, buf);
                    ClipboardReceived?.Invoke(Encoding.UTF8.GetString(buf));
                }
                else if (type == 1) ReadExact(s, h); // ack clipboard (8 byte)
                else if (type == 2) // uhid output
                {
                    ReadExact(s, h[..4]);
                    var buf = new byte[BinaryPrimitives.ReadUInt16BigEndian(h[2..])];
                    ReadExact(s, buf);
                }
                else break;
            }
        }
        catch { /* đóng */ }
    }

    /// <summary>
    /// Gửi lệnh điều khiển: chỉ XẾP HÀNG (không bao giờ bắt luồng giao diện chờ socket); một tác vụ nền ghi lần lượt,
    /// giữ đúng thứ tự. Hàng đầy (kết nối kẹt) → bỏ lệnh thay vì làm đơ chuột.
    /// </summary>
    public bool Send(byte[] msg)
    {
        if (!Running || control == null) return false;
        if (!sendQ.Writer.TryWrite(msg)) return false;
        Interlocked.Exchange(ref lastIo, Environment.TickCount64);
        return true;
    }

    // không giới hạn và KHÔNG BAO GIỜ bỏ lệnh chạm/phím/chữ (trước đây hàng đầy là bỏ → mất thao tác khi điều khiển nhiều máy)
    readonly Channel<byte[]> sendQ = Channel.CreateUnbounded<byte[]>(new UnboundedChannelOptions { SingleReader = true });

    /// <summary>Chỉ để đo so sánh (CoreTest): false = ghi từng lệnh một như bản cũ.</summary>
    public static bool BatchWrites = true;

    /// <summary>
    /// Ghi lệnh điều khiển xuống máy. Mỗi lần ghi là 1 gói adb và adb phải chờ máy xác nhận gói trước — điều khiển đồng bộ
    /// 100 máy × ~120 lần di chuột/giây = 12.000 gói/giây, đường USB bận là lệnh dồn lại (trễ). Nên: gom mọi lệnh đang chờ
    /// thành MỘT lần ghi, và trong lô đó bỏ các điểm "di chuyển" đã cũ của cùng một ngón (chỉ giữ điểm mới nhất trước lệnh
    /// tiếp theo của ngón đó). Chạm xuống / nhấc lên / phím / chữ luôn được giữ nguyên thứ tự.
    /// </summary>
    async Task WriterLoop()
    {
        var batch = new List<byte[]>(64);
        var buf = new MemoryStream(4096);
        try
        {
            var r = sendQ.Reader;
            while (await r.WaitToReadAsync().ConfigureAwait(false))
            {
                if (!BatchWrites) { while (r.TryRead(out var one)) await control!.WriteAsync(one).ConfigureAwait(false); continue; }
                batch.Clear();
                while (batch.Count < 1024 && r.TryRead(out var m)) batch.Add(m);
                buf.SetLength(0);
                for (int i = 0; i < batch.Count; i++)
                    if (!IsStaleMove(batch, i)) buf.Write(batch[i]);
                await control!.WriteAsync(buf.GetBuffer().AsMemory(0, (int)buf.Length)).ConfigureAwait(false);
                Interlocked.Add(ref ControlWrites, 1);
            }
        }
        catch { Close("control đóng"); }
    }

    /// <summary>Số lần ghi điều khiển (đo).</summary>
    public long ControlWrites;

    static bool IsTouch(byte[] m) => m.Length == 32 && m[0] == ControlMessages.InjectTouch;

    /// <summary>Điểm di chuyển mà ngay sau đó (trong cùng lô) cùng ngón đó còn một điểm di chuyển mới hơn → bỏ được.</summary>
    static bool IsStaleMove(List<byte[]> b, int i)
    {
        var m = b[i];
        if (!IsTouch(m) || m[1] != ControlMessages.ActionMove) return false;
        var pid = m.AsSpan(2, 8);
        for (int j = i + 1; j < b.Count; j++)
        {
            var n = b[j];
            if (IsTouch(n) && n.AsSpan(2, 8).SequenceEqual(pid)) return n[1] == ControlMessages.ActionMove;
        }
        return false;
    }

    public void RequestKeyFrame()
    {
        if (!Options.Video) return;
        long now = Environment.TickCount64;
        if (now - lastResetAt < 800) return;
        if (Send(ControlMessages.Empty(ControlMessages.ResetVideo))) lastResetAt = now;
    }

    /// <summary>Chạm theo toạ độ chuẩn hoá 0..1.</summary>
    public bool Touch(byte action, double nx, double ny, long pointerId = ControlMessages.PointerIdGenericFinger)
    {
        if (Width == 0 || Height == 0) return false;
        int x = (int)Math.Round(Math.Clamp(nx, 0, 1) * (Width - 1));
        int y = (int)Math.Round(Math.Clamp(ny, 0, 1) * (Height - 1));
        return Send(ControlMessages.Touch(action, pointerId, x, y, Width, Height, action == ControlMessages.ActionUp ? 0 : 1));
    }

    public bool Scroll(double nx, double ny, float h, float v)
    {
        if (Width == 0 || Height == 0) return false;
        return Send(ControlMessages.Scroll((int)(nx * (Width - 1)), (int)(ny * (Height - 1)), Width, Height, h, v));
    }

    public void KeyPress(int code, int meta = 0)
    {
        Send(ControlMessages.Keycode(0, code, 0, meta));
        Send(ControlMessages.Keycode(1, code, 0, meta));
    }

    /// <summary>Gõ văn bản: ASCII ngắn gõ trực tiếp; còn lại (tiếng Việt, emoji, dài) dán qua clipboard.</summary>
    public void TypeText(string s, bool paste = false)
    {
        if (string.IsNullOrEmpty(s)) return;
        bool ascii = s.All(c => c >= 0x20 && c <= 0x7e);
        if (ascii && !paste && s.Length <= 300) Send(ControlMessages.Text(s));
        else Send(ControlMessages.SetClipboardMsg(s, paste: true));
    }

    int closedFlag;
    void Close(string reason)
    {
        if (Interlocked.Exchange(ref closedFlag, 1) != 0) return;
        Closed = true;
        Running = false;
        Live.TryRemove(this, out _);
        sendQ.Writer.TryComplete();
        CloseSockets();
        Ended?.Invoke(reason);
    }

    volatile bool disposed;
    public void Dispose() { disposed = true; Close("dừng"); }
}
