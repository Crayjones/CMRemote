#pragma once
#include "SshHostKeyReview.h"
#include "SshWorker.h"
#include "TunnelRoute.h"
#include <vector>

// One jump host: a saved SSH connection and the sign-in for it.
struct TunnelHop {
    QString name;
    SessionTarget target;
    rust::Box<rm::ssh::Authentication> authentication;
};
// Shared so that it can wait in callbacks; used once.
using TunnelHops = std::shared_ptr<std::vector<TunnelHop>>;

// Signs in to each jump host through the one before it and gives the way past the last.
class SshTunnel final : public QObject {
    Q_OBJECT
public:
    // Questions about the jump hosts' keys appear over the window, which also owns this object.
    SshTunnel(SshHostKeyService* trust, QWidget* window) : QObject(window), trust_(trust), window_(window) {}
    ~SshTunnel() override { stop(); }
    // The nearest jump host comes first.
    void start(TunnelHops hops);
    void stop();
signals:
    // Each worker outlives this object until its thread has ended.
    void workerStarted(SshWorker* worker);
    void progress(QString text);
    void ready(TunnelRoute route);
    // Before or after ready. The tunnel is stopped by then.
    void failed(QString text);
private:
    void next(const TunnelRoute& via);
    const QPointer<SshHostKeyService> trust_;
    QWidget* const window_;
    QPointer<SshHostKeyReview> review_;
    TunnelHops hops_;
    size_t index_ = 0;
    quint64 generation_ = 0;
    QList<QPointer<SshWorker>> workers_;
};
