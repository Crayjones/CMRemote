#pragma once
#include "RdpTarget.h"
#include "RdpGraphicsPolicy.h"
#include "PerformanceTrace.h"
#include "DesktopUpdate.h"
#include "RdpInputQueue.h"
#include "RemoteCursor.h"
#include "Credentials.h"
#include "TunnelRoute.h"
#include "VncCertificates.h"
#include <memory>
#include <QImage>
#include <QSize>
#include <QThread>
#include <atomic>
#include <condition_variable>
#include <deque>
#include <mutex>

struct RdpConfig {
    QString host, username, configDirectory;
    QByteArray password;
    quint16 port = 3389;
    bool clipboard = false;
    QString domain;
    RdpOptions options;
    QSize panelSize{1024, 768}, screenSize;
    qreal devicePixelRatio = 1; // the panel's screen, for full resolution and the automatic scale
    std::shared_ptr<PerformanceTrace> performance;
    RdpGraphicsPolicy graphicsPolicy = RdpGraphicsPolicy::Gfx;
    TunnelRoute via;
    // Imported certificate authorities (DER) and the servers whose certificate is always trusted.
    QList<QByteArray> authorities = {};
    QList<VncPinnedServer> trustedServers = {};
};
struct rdp_context;
struct rdp_settings;
class RdpWorker final : public QThread {
    Q_OBJECT
public:
    // Last negotiated desktop; valid once desktopNegotiated has been emitted.
    QSize negotiatedDesktop() const { const auto value = negotiated_.load(); return QSize(int(value >> 32), int(value & 0xffffffffu)); }
    quint32 negotiatedColorDepth() const { return negotiatedDepth_.load(); }
    explicit RdpWorker(RdpConfig config, QObject* parent = nullptr);
    ~RdpWorker() override;
    void stop();
    void key(quint32 scan, bool down, bool repeat);
    void text(QString text);
    void pointer(quint16 flags, quint16 x, quint16 y);
    // Sent only when the server advertised relative mouse input.
    void relativePointer(quint16 flags, qint16 dx, qint16 dy);
    // size in remote pixels; scale: the desktop scale percent (RdpOptions::desktopScale), 0 keeps the current one.
    void resizeDesktop(QSize size, quint32 scale = 0);
    void localClipboard(QString text);
    void clipboardText(QString text, ClipboardStamp stamp);
    void configureClipboard(ClipboardControl control);
    // Host files on the clipboard (empty: none), offered to the server with the text's stamp.
    void clipboardFiles(QStringList paths, ClipboardStamp stamp);
    // Copies remote file list `list` into an existing folder; progress and the outcome arrive as signals.
    void downloadFiles(QString directory, quint64 list);
    void cancelDownload();
    // Answer to credentialsRequired; nullopt cancels the connection.
    void provideCredentials(std::optional<TransientCredentials> credentials);
    // Answer to certificateReviewRequired. The connection waits for it, or for stop().
    void answerCertificate(bool trusted);
    DesktopUpdate takeUpdate();
    QImage takeFrame();
    std::optional<RemoteCursor> takeCursor() { return pendingCursor_.take(); }
    std::optional<ClipboardDelivery> takeClipboard();
    FrameStamp takenFrameStamp();
    static QImage copyFramebuffer(const uchar* bytes, int width, int height, int stride);
    static bool applyProfileSettings(rdp_settings* settings, const SessionTarget& target, QSize panelSize, QSize screenSize = {}, qreal devicePixelRatio = 1);
signals:
    void frameAvailable();
    void cursorAvailable();
    void stateChanged(QString state, QString detail);
    void remoteClipboard(QString text);
    void clipboardAvailable();
    // files == 0: the remote clipboard holds no files. List ids never repeat within a worker.
    void remoteFilesChanged(quint64 list, int files, quint64 bytes, ClipboardStamp stamp);
    void fileTransferProgress(quint64 done, quint64 total);
    void fileTransferFinished(bool success, QString message);
    void clipboardNotice(QString text);
    // FreeRDP asked for credentials during connection setup (gateway or server).
    void credentialsRequired(bool gateway, QString endpoint, QString username, QString domain);
    // The server or gateway sent a certificate nothing vouches for; nothing was sent to it since.
    void certificateReviewRequired(bool gateway, VncCertificateReview review);
    void resizeAvailable(bool available);
    void desktopNegotiated(QSize size, quint32 colorDepth);
    void relativePointerAvailable(bool available);
    // Server moved the cursor (SetCursorPos on the remote), in desktop pixels.
    void remotePointerMoved(QPoint position);
protected:
    void run() override;
private:
    struct Context;
    using Command = RdpInputQueue::Command;
    void enqueue(Command command);
    void checkInputResult(RdpInputQueue::Result result);
    bool publish(const uchar* bytes, QSize size, int stride, const QRegion& damage, FrameStamp stamp);
    std::optional<TransientCredentials> credentials(bool gateway, const QString& endpoint, const QString& username, const QString& domain);
    bool certificateTrusted(bool gateway, const QString& host, quint16 port, const QByteArray& pem, const QByteArray& stored);
    RdpConfig config_;
    std::atomic_bool stopping_{false};
    std::atomic<quint64> negotiated_{0}; // width << 32 | height, set before desktopNegotiated
    std::atomic<quint32> negotiatedDepth_{0};
    std::atomic<quint32> desktopScale_{100}; // sent with each display-control resize
    std::mutex lifetimeMutex_, frameMutex_, credentialsMutex_;
    rdp_context* context_ = nullptr;
    RdpInputQueue input_;
    DesktopUpdateAccumulator pendingUpdate_;
    RemoteCursorMailbox pendingCursor_;
    std::mutex clipboardMutex_;
    std::optional<ClipboardDelivery> pendingClipboard_;
    bool clipboardNotificationPending_ = false;
    QImage compatibilityFrame_;
    FrameStamp takenStamp_;
    quint64 pendingPublishedNs_ = 0, frameSequence_ = 0;
    std::condition_variable credentialsCv_;
    QString tunnelError_; // worker thread only
    bool certificateRejected_ = false, credentialsAnswered_ = false;
    std::optional<TransientCredentials> credentialAnswer_;
    std::optional<bool> certificateAnswer_;
    QList<VncPinnedServer> acceptedCertificates_; // worker thread only: approved for this connection
};
