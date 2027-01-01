#include "SshHostKeyReview.h"
#include "SshHostKeyDialog.h"
#include "SessionPane.h"
#include <QTimer>
#include <utility>

SshHostKeyReview::SshHostKeyReview(SshHostKeyService* trust, SshHostKey key, quint64 generation, QWidget* window)
    : QObject(window), trust_(trust), key_(std::move(key)), generation_(generation), window_(window) {
    // The owner connects to answered() first.
    QTimer::singleShot(0, this, [this] { check(); });
}
SshHostKeyReview::~SshHostKeyReview() {
    answered_ = true; // closing the dialog is not an answer
    if (trust_ && !request_.isEmpty()) trust_->cancel(request_);
    if (dialog_) dialog_->close();
}
void SshHostKeyReview::check() {
    if (!trust_) { answer(false, "The list of trusted SSH server keys is not available."); return; }
    request_ = trust_->check(key_, generation_, [owner = QPointer<SshHostKeyReview>(this)](const SshHostKeyReply& result) { if (owner) owner->reply(result); });
}
void SshHostKeyReview::reply(const SshHostKeyReply& result) {
    if (answered_) return;
    if (result.allowed) { answer(true); return; }
    // Another window changed the list meanwhile: look again.
    if (result.conflict && !request_.isEmpty()) { request_.clear(); check(); return; }
    if (result.canceled || !result.result.ok || !result.inspection) {
        answer(false, result.result.error.isEmpty() ? "The SSH server key could not be checked." : result.result.error); return;
    }
    const auto decided = [owner = QPointer<SshHostKeyReview>(this)](SshHostKeyDecision decision) {
        if (!owner || owner->answered_) return;
        if (decision == SshHostKeyDecision::Cancel || !owner->trust_) { owner->answer(false); return; }
        owner->trust_->decide(owner->request_, owner->generation_, decision, [owner](const SshHostKeyReply& next) { if (owner) owner->reply(next); });
    };
    dialog_ = result.committed && !result.result.warning.isEmpty() ? new SshHostKeyDialog(result, decided, window_) : new SshHostKeyDialog(*result.inspection, decided, window_);
    returnToWindow(dialog_); dialog_->show(); dialog_->raise(); dialog_->activateWindow();
}
void SshHostKeyReview::answer(bool allowed, const QString& error) {
    if (std::exchange(answered_, true)) return;
    deleteLater(); emit answered(allowed, error);
}
