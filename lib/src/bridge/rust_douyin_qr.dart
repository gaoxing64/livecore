//! 抖音扫码登录协议门面（纯类型翻译与转发，零协议逻辑）。
//!
//! 纪律（AC-39 / J-6 / AC-40）：URL、拦截脚本、状态机事件解析、Cookie 合并优先级与
//! 脱敏策略全部在 `slive_core::platforms::douyin::qr_login`（Rust）。

import 'package:livecore/src/rust/api/slive/douyin.dart' as rust_douyin;
import 'package:livecore/src/rust/api/slive/models/account.dart' as rust_acc;

/// 抖音扫码登录配置（单一协议真源）。
class DouyinQrLoginConfig {
  const DouyinQrLoginConfig({
    required this.entryUrl,
    required this.fallbackEntryUrls,
    required this.cookieVerifyUrl,
    required this.cookieDomains,
    required this.cookieUrls,
    required this.loginCookieKeys,
    required this.extraCookieKeys,
    required this.getQrcodePath,
    required this.checkQrconnectPath,
    required this.pollIntervalMs,
    required this.rateLimitBackoffSecs,
    required this.verificationKeywords,
    required this.verificationIframePatterns,
    required this.bridgeHandlerName,
  });

  final String entryUrl;
  final List<String> fallbackEntryUrls;
  final String cookieVerifyUrl;
  final List<String> cookieDomains;
  final List<String> cookieUrls;
  final List<String> loginCookieKeys;
  final List<String> extraCookieKeys;
  final String getQrcodePath;
  final String checkQrconnectPath;
  final int pollIntervalMs;
  final int rateLimitBackoffSecs;
  final List<String> verificationKeywords;
  final List<String> verificationIframePatterns;
  final String bridgeHandlerName;
}

/// 抖音扫码登录协议事件类型。
enum DouyinQrLoginEventKind {
  qrCode,
  waiting,
  scanned,
  confirmed,
  expired,
  rateLimited,
  needsVerification,
  error,
}

/// 解析后的抖音扫码登录事件。
class DouyinQrLoginEvent {
  const DouyinQrLoginEvent({
    required this.kind,
    this.qrcodeBase64,
    this.qrcodeIndexUrl,
    this.expireAt,
    this.redirectUrl,
    this.errorCode,
    this.retryAfterSecs,
    required this.message,
  });

  final DouyinQrLoginEventKind kind;
  final String? qrcodeBase64;
  final String? qrcodeIndexUrl;
  final int? expireAt;
  final String? redirectUrl;
  final int? errorCode;
  final int? retryAfterSecs;
  final String message;
}

/// 从 WebView Cookie 存储读取的单条 Cookie。
class DouyinQrCookie {
  const DouyinQrCookie({
    required this.name,
    required this.value,
    required this.domain,
  });

  final String name;
  final String value;
  final String domain;

  @override
  String toString() => 'DouyinQrCookie(name: $name, domain: $domain, value: <redacted>)';
}

/// Cookie 去重合并结果。
class DouyinQrMergedCookies {
  const DouyinQrMergedCookies({
    required this.hasLoginCookie,
    required this.cookieHeader,
    required this.credentialJson,
    required this.presentKeys,
  });

  final bool hasLoginCookie;
  final String cookieHeader;
  final String credentialJson;
  final List<String> presentKeys;

  @override
  String toString() =>
      'DouyinQrMergedCookies(hasLoginCookie: $hasLoginCookie, presentKeys: $presentKeys)';
}

/// 抖音扫码登录协议门面（全部规则在 Rust 侧执行）。
class RustDouyinQrProtocol {
  const RustDouyinQrProtocol._();

  /// 获取默认扫码登录配置。
  static DouyinQrLoginConfig config() => _toConfig(rust_douyin.douyinQrConfig());

  /// 生成供 InAppWebView / WebKitGTK 注入的 `documentStart` 拦截脚本。
  static String buildInterceptScript() => rust_douyin.douyinQrInterceptScript();

  /// 解析来自 WebView JS 桥接层的原始 JSON 事件。
  static DouyinQrLoginEvent parseEvent(String rawJson) =>
      _toEvent(rust_douyin.douyinQrParseEvent(rawJson: rawJson));

  /// 按域名优先级去重合并抖音 Cookie（含 `HttpOnly`），过滤空值与 `'deleted'`。
  static DouyinQrMergedCookies mergeCookies(List<DouyinQrCookie> cookies) {
    final result = rust_douyin.douyinQrMergeCookies(
      cookies: cookies
          .map(
            (c) => rust_acc.DouyinCookieInput(
              name: c.name,
              value: c.value,
              domain: c.domain,
            ),
          )
          .toList(growable: false),
    );
    return DouyinQrMergedCookies(
      hasLoginCookie: result.hasLoginCookie,
      cookieHeader: result.cookieHeader,
      credentialJson: result.credentialJson,
      presentKeys: result.presentKeys,
    );
  }

  static DouyinQrLoginConfig _toConfig(rust_acc.DouyinQrConfig v) =>
      DouyinQrLoginConfig(
        entryUrl: v.entryUrl,
        fallbackEntryUrls: v.fallbackEntryUrls,
        cookieVerifyUrl: v.cookieVerifyUrl,
        cookieDomains: v.cookieDomains,
        cookieUrls: v.cookieUrls,
        loginCookieKeys: v.loginCookieKeys,
        extraCookieKeys: v.extraCookieKeys,
        getQrcodePath: v.getQrcodePath,
        checkQrconnectPath: v.checkQrconnectPath,
        pollIntervalMs: v.pollIntervalMs,
        rateLimitBackoffSecs: v.rateLimitBackoffSecs,
        verificationKeywords: v.verificationKeywords,
        verificationIframePatterns: v.verificationIframePatterns,
        bridgeHandlerName: v.bridgeHandlerName,
      );

  static DouyinQrLoginEvent _toEvent(rust_acc.DouyinQrEvent v) =>
      DouyinQrLoginEvent(
        kind: switch (v.kind) {
          rust_acc.DouyinQrEventKind.qrCode => DouyinQrLoginEventKind.qrCode,
          rust_acc.DouyinQrEventKind.waiting => DouyinQrLoginEventKind.waiting,
          rust_acc.DouyinQrEventKind.scanned => DouyinQrLoginEventKind.scanned,
          rust_acc.DouyinQrEventKind.confirmed =>
            DouyinQrLoginEventKind.confirmed,
          rust_acc.DouyinQrEventKind.expired => DouyinQrLoginEventKind.expired,
          rust_acc.DouyinQrEventKind.rateLimited =>
            DouyinQrLoginEventKind.rateLimited,
          rust_acc.DouyinQrEventKind.needsVerification =>
            DouyinQrLoginEventKind.needsVerification,
          rust_acc.DouyinQrEventKind.error => DouyinQrLoginEventKind.error,
        },
        qrcodeBase64: v.qrcodeBase64,
        qrcodeIndexUrl: v.qrcodeIndexUrl,
        expireAt: v.expireAt?.toInt(),
        redirectUrl: v.redirectUrl,
        errorCode: v.errorCode?.toInt(),
        retryAfterSecs: v.retryAfterSecs,
        message: v.message,
      );
}
