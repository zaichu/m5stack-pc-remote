use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// PC死活確認のTCP接続タイムアウト。長くすると画面更新とTelegram応答が遅くなる。
pub const STATUS_PROBE_TIMEOUT: Duration = Duration::from_millis(800);

/// 旧NVSのホスト名は名前解決でブロックするため、UI側は解決済みの宛先を使う。
pub fn check_pc_online(addr_text: &str, timeout: Duration) -> Option<bool> {
    check_pc_online_cached(&resolve_status_addr_once(addr_text), timeout)
}

/// 起動時に1回だけ呼ぶSTATUS確認先の解決。IPリテラルはDNSを引かない。
/// 解決結果の保持と再解決の判断は呼び出し側が行い、UIループ内ではDNSを引かない。
/// 複数アドレスは順序どおり返し、先頭1件への切り捨てはしない。
pub fn resolve_status_addr_once(addr_text: &str) -> Vec<SocketAddr> {
    config_validation::resolve_status_addr_with(addr_text, |trimmed| {
        trimmed
            .to_socket_addrs()
            .map_or_default(std::iter::Iterator::collect)
    })
}

/// 解決済みの確認先への疎通確認。DNSを引かないためUIループから呼べる。
/// 複数アドレスは順に試し、いずれかが成功すればオンにする(従来の
/// `check_pc_online` と同じフォールバック)。
pub fn check_pc_online_cached(addrs: &[SocketAddr], timeout: Duration) -> Option<bool> {
    online_state::pc_online_from_probes(addrs.iter().map(|addr| {
        TcpStream::connect_timeout(addr, timeout)
            .map(drop)
            .map_err(|e| e.kind())
    }))
}
