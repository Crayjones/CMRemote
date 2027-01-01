#include "SshTunnel.h"

void SshTunnel::start(TunnelHops hops) { stop(); hops_ = std::move(hops); index_ = 0; next({}); }
void SshTunnel::stop() {
    ++generation_; hops_.reset(); delete review_;
    // The last hop runs inside the others, so it ends first.
    for (auto i = workers_.crbegin(); i != workers_.crend(); ++i) if (*i) (*i)->stop();
    workers_.clear();
}
void SshTunnel::next(const TunnelRoute& via) {
    if (index_ == hops_->size()) { emit ready(via); return; }
    auto& hop = hops_->at(index_++); const auto label = "SSH tunnel \"" + hop.name + "\""; const auto generation = generation_;
    SshWorker* worker = nullptr;
    try { worker = new SshWorker(hop.target, std::move(hop.authentication), generation, nullptr, {}, via, true); }
    catch (const std::exception& error) { const auto text = label + ": " + QString::fromUtf8(error.what()); stop(); emit failed(text); return; }
    workers_ << worker; connect(worker, &SshWorker::finished, worker, &QObject::deleteLater); emit workerStarted(worker);
    connect(worker, &SshWorker::hostKey, this, [this, worker, generation, label](const QString& request, const SshHostKey& key, quint64) {
        if (generation != generation_) return;
        delete review_; review_ = new SshHostKeyReview(trust_, key, generation, window_);
        connect(review_, &SshHostKeyReview::answered, this, [this, worker, generation, label, request](bool allowed, const QString& error) {
            if (generation != generation_) return;
            if (error.isEmpty()) worker->answerHost(request, generation, allowed);
            else { stop(); emit failed(label + ": " + error); }
        });
    });
    connect(worker, &SshWorker::phaseChanged, this, [this, worker, generation, label](SshWorker::Phase phase, const QString& error, quint64) {
        using Phase = SshWorker::Phase; if (generation != generation_) return;
        if (phase == Phase::Connected) next(worker->route());
        else if (phase == Phase::Failed || phase == Phase::Disconnected || phase == Phase::Cancelled) { stop(); emit failed(label + ": " + (error.isEmpty() ? "the connection was closed." : error)); }
        else emit progress(label + (phase == Phase::Authenticating ? " — authenticating" : phase == Phase::WaitingTrust ? " — verify server key" : " — connecting"));
    });
    emit progress(label + " — connecting");
}
