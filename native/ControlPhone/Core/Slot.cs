namespace ControlPhone.Core;

/// <summary>
/// Một chỗ trong giới hạn "tối đa N máy cùng lúc", tự trả sau maxMs dù việc chưa xong. Máy bị treo (cáp / box lỗi: adb thấy máy nhưng lệnh
/// không bao giờ trả lời) chỉ được bắt chính nó phải chờ, không được chiếm chỗ của các máy khác. Đã gặp trong nhật ký: 6 máy treo cùng lúc
/// là hết 6 chỗ khởi động, cả dàn không máy nào vào được; 1 máy treo ở bước chép server giữ chỗ 128 giây mỗi lần thử, lặp lại hàng giờ.
/// </summary>
sealed class Slot : IDisposable
{
    readonly SemaphoreSlim lim;
    readonly Timer timer;
    int released;

    Slot(SemaphoreSlim lim, int maxMs)
    {
        this.lim = lim;
        timer = new Timer(_ => Release(), null, maxMs, Timeout.Infinite);
    }

    public static async Task<Slot> TakeAsync(SemaphoreSlim lim, int maxMs, CancellationToken ct)
    {
        await lim.WaitAsync(ct).ConfigureAwait(false);
        return new Slot(lim, maxMs);
    }

    /// <summary>Trả chỗ sớm (gọi nhiều lần cũng được).</summary>
    public void Release() { if (Interlocked.Exchange(ref released, 1) == 0) lim.Release(); }

    public void Dispose() { timer.Dispose(); Release(); }
}
