using System.ComponentModel;
using ControlPhone.Scrcpy;
using ControlPhone.Video;

namespace ControlPhone.Core;

/// <summary>
/// Một điện thoại (1 ô trên lưới). Có thể có nhiều đường kết nối (USB + WiFi) — chỉ 1 đường đang dùng.
/// Mọi thuộc tính hiển thị chỉ được sửa trên luồng giao diện; gọi <see cref="Changed"/> để cập nhật ô.
/// </summary>
public sealed class PhoneDevice : INotifyPropertyChanged
{
    static int vidCounter;

    public string Id { get; internal set; }
    public int Vid { get; } = Interlocked.Increment(ref vidCounter);
    public bool Pending { get; internal set; }   // ô thông báo: máy chưa cho phép / offline / lỗi đọc thông tin

    /// <summary>addr → "usb" | "wifi".</summary>
    public Dictionary<string, string> Transports { get; } = [];
    public string? ActiveAddr { get; internal set; }
    public string? Transport => ActiveAddr != null && Transports.TryGetValue(ActiveAddr, out var t) ? t : null;
    public bool HasUsb => Transports.ContainsValue("usb");
    public bool HasWifi => Transports.ContainsValue("wifi");

    // ---- thông tin máy ----
    public string Model { get; internal set; } = "";
    public string Manufacturer { get; internal set; } = "";
    public string Android { get; internal set; } = "";
    public int Sdk { get; internal set; }
    public bool Root { get; internal set; }
    public string AndroidId { get; internal set; } = "";
    public int? Battery { get; internal set; }
    public bool Charging { get; internal set; }
    public double? Temp { get; internal set; }
    public string Ip { get; internal set; } = "";
    public bool? ScreenOn { get; internal set; }
    /// <summary>Note 9 LineageOS 20: cần file autoboot (không có thì máy tắt khi cắm cáp sẽ kẹt ở màn hình sạc).</summary>
    public bool AutoBootTarget { get; internal set; }
    public bool AutoBootOk { get; internal set; }

    // ---- trạng thái ----
    public string Status { get; internal set; } = "offline"; // online | connecting | offline | unauthorized | error | authorizing
    public string Error { get; internal set; } = "";
    public bool Zoomed => HqRefs > 0;
    public bool Paused => !Pending && Store.State.Devices.TryGetValue(Id, out var m) && m.Paused;
    public bool SoloHidden => !Pending && Store.State.Solo is { Count: > 0 } s && !s.Contains(Id);
    public bool IsOnline => Status == "online";

    // ---- giao diện ----
    bool selected, active, hasFrame;
    public bool IsSelected { get => selected; set { if (selected != value) { selected = value; Raise(nameof(IsSelected)); } } }
    public bool IsActive { get => active; set { if (active != value) { active = value; Raise(nameof(IsActive)); } } }
    public bool HasFrame { get => hasFrame; set { if (hasFrame != value) { hasFrame = value; Changed(); } } }
    public static bool Live = true; // nút "Đang xem / Đã tạm dừng" (toàn bộ)

    public DeviceMeta Meta => Pending ? new DeviceMeta() : Store.Meta(Id);
    public int Num => Pending ? 0 : Meta.Num;
    public string Label => Pending ? "" : Meta.Label;
    public IReadOnlyList<string> Groups => Pending ? [] : Meta.Groups;
    public string Serial => ActiveAddr ?? Transports.Keys.FirstOrDefault() ?? Id;
    public string DisplayName => !string.IsNullOrEmpty(Label) ? Label : !string.IsNullOrEmpty(Model) ? Model : Serial;
    public string NumText => Pending ? "?" : Num.ToString("00");
    public int VideoW { get; internal set; }
    public int VideoH { get; internal set; }

    public string BatteryText => Battery is int b ? b + "%" : "";
    public string BatteryKind => Battery is null ? "" : Charging ? "chg" : Battery <= 20 ? "low" : "";
    public string BatteryTip => Battery is null ? "" : I18n.T("Pin") + (Charging ? " " + I18n.T("(đang sạc)") : "") + (Temp is double t ? $" · {t}°C" : "");
    public bool PcKeyboardOn => !Pending && Meta.PcKeyboard;
    public bool UsbActive => Transport == "usb";
    public bool WifiActive => Transport == "wifi";

    // ---- lớp phủ trạng thái (giống bản web) ----
    public string OverlayKind
    {
        get
        {
            if (Pending || Status == "offline") return "err";
            if (Status == "connecting" && StartFails >= 3) return "err"; // lỗi lặp lại: báo rõ, không quay vòng "đang kết nối" mãi
            if (InRecovery && IsOnline) return HasFrame ? "" : "spin"; // recovery: ô luôn có hình (cùng nguồn với màn hình lớn)
            if ((Zoomed || Paused) && IsOnline) return "soft";
            if (Status == "connecting" || !HasFrame) return "spin";
            return Live ? "" : "pause";
        }
    }
    public string OverlayTitle
    {
        get
        {
            if (Pending) return Status;
            if (Status == "offline") return I18n.T("Mất kết nối");
            if (Status == "connecting" && StartFails >= 3) return I18n.T("Không khởi động được scrcpy trên máy này (Android {0})", Android);
            if (Zoomed && IsOnline) return I18n.T("Đang xem ở màn hình lớn");
            if (Paused && IsOnline) return I18n.T("Tạm dừng xem");
            if (Status == "connecting" || !HasFrame) return IsOnline && Error == "" ? "" : (Error != "" ? I18n.T(Error) : I18n.T("Đang kết nối…"));
            return "";
        }
    }
    public string OverlaySub =>
        Pending ? I18n.T(Error)
        : Status == "connecting" && StartFails > 0 && LastStartError != ""
            ? I18n.T(LastStartError[..Math.Min(220, LastStartError.Length)]) + (StartFails >= 3 ? "\n" + I18n.T("Tự thử lại (cách nhau tối đa 30 giây) · nhật ký: data\\logs") : "")
        : Paused && IsOnline && !Zoomed ? I18n.T("Vẫn điều khiển được")
        // máy ở màn hình sạc (LPM) không hiện trên USB: chỉ còn cách bấm nút nguồn
        : Status == "offline" && AutoBootTarget && !AutoBootOk ? I18n.T("Chưa có autoboot: máy có thể đang ở màn hình sạc — bấm nút nguồn máy này một lần")
        : "";
    public bool ShowOverlay => OverlayKind != "";
    public bool ShowSpinner => OverlayKind == "spin";

    public string Tooltip =>
        $"{DisplayName}\n{Model} · Android {Android}\n{string.Join("\n", Transports.Select(t => t.Value.ToUpper() + ": " + t.Key))}{(Ip != "" ? "\nIP: " + Ip : "")}\n\n" +
        I18n.T("Click: chọn máy này · Ctrl+click: thêm/bớt vào nhóm · Nhấp đúp: mở lớn · Chuột phải: menu");

    // ---- phiên & giải mã (DeviceManager quản lý) ----
    internal ScrcpySession? Thumb, Hq;
    internal H264Decoder? ThumbDecoder, HqDecoder;
    internal int HqRefs, HqFails;
    internal int RestartDelayMs = 1000;
    /// <summary>Số lần liên tiếp không khởi động được scrcpy-server + lỗi gần nhất (giữ hiện trên ô trong lúc thử lại).</summary>
    internal int StartFails;
    /// <summary>Số thứ tự lệnh đổi USB ↔ WiFi gần nhất: lệnh cũ còn chạy dở mà đã có lệnh mới thì bỏ (lệnh bấm sau cùng thắng).</summary>
    internal int SwitchSeq;
    internal string LastStartError = "";
    internal CancellationTokenSource? RestartCts;
    internal int InfoBusy, ProbeFails;
    internal bool Visible = true;      // ô đang nằm trong vùng nhìn thấy (ngoài vùng: không giải mã)
    internal long WatchSince, WatchFrames; internal bool WatchKf; internal int WatchResets; internal bool Watching;

    // phiên nhận điều khiển: phiên lưới; trong lúc nó đang được thay (chuyển chế độ) thì phiên cũ vẫn giữ điều khiển; rồi tới phiên màn hình lớn
    public ScrcpySession? ControlSession => Thumb is { Running: true } t ? t : PrevThumb is { Running: true } p ? p : Hq is { Running: true } h ? h : null;
    /// <summary>Phiên lưới cũ tạm giữ điều khiển trong lúc phiên mới đang khởi động (không làm gián đoạn thao tác).</summary>
    internal ScrcpySession? PrevThumb;
    /// <summary>Khung cho ô lưới: luồng "tăng tốc" (máy đang trỏ chuột, 30 khung/giây) khi đã có hình, ngược lại luồng lưới.</summary>
    public FrameBuffer? Frames => Recovery != null ? Recovery.Output : BoostReady && BoostDecoder != null ? BoostDecoder.Output : ThumbDecoder?.Output;
    /// <summary>Máy đang ở recovery (TWRP...): hình + điều khiển qua helper riêng, không có phiên scrcpy nào.</summary>
    internal Recovery.RecoverySession? Recovery;
    public bool InRecovery => Recovery != null;
    // luồng tăng tốc cho máy đang được trỏ chuột / điều khiển (lưới chạy thưa cho nhẹ, máy đang thao tác thì mượt)
    /// <summary>Máy không có bộ mã hoá phần mềm OMX.google → dùng bộ mã hoá mặc định.</summary>
    internal bool NoSwEncoder;
    internal bool NoCodecOptions; // bộ mã hoá của máy chết khi có video_codec_options (S20+ Exynos 990)
    internal ScrcpySession? Boost;
    internal H264Decoder? BoostDecoder;
    internal volatile bool BoostReady;
    internal CancellationTokenSource? BoostOffCts;
    internal long BoostSince;
    public FrameBuffer? HqFrames => Recovery != null ? Recovery.HqOutput : HqDecoder?.Output;

    public PhoneDevice(string id) { Id = id; }

    public event PropertyChangedEventHandler? PropertyChanged;
    void Raise(string n) => PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(n));
    /// <summary>Cập nhật mọi ràng buộc hiển thị của ô.</summary>
    public void Changed() => PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(string.Empty));
    /// <summary>Chỉ nhiệt độ pin đổi (nằm trong chú thích khi trỏ chuột): không bắt cả ô vẽ lại.</summary>
    internal void TempChanged() => Raise(nameof(BatteryTip));

    /// <summary>Máy bị xoá khỏi danh sách: trả lại bộ nhớ của các bộ giải mã (bộ nhớ FFmpeg, .NET không tự dọn).</summary>
    internal void DisposeDecoders()
    {
        BoostReady = false;
        ThumbDecoder?.Dispose(); HqDecoder?.Dispose(); BoostDecoder?.Dispose();
        ThumbDecoder = HqDecoder = BoostDecoder = null;
    }
}
