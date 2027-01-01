#include "ApplicationPreferences.h"
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QThread>

namespace {
PreferenceReply access(const QString& path, bool write, PreferenceValues values) {
    PreferenceReply reply{values, {true, {}, {}}};
    if (path.isEmpty() && !write) return reply;
    if (path.isEmpty() || !QFileInfo(path).isAbsolute()) { reply.result = {false, "An explicit application-data preferences path is required.", {}}; return reply; }
    AtomicFile file(path); QByteArray bytes; bool exists = false; QJsonObject saved;
    if (!file.load(bytes, exists, 65536)) { reply.result = {false, "Cannot read application preferences: unsafe path or oversized file.", {}}; return reply; }
    if (exists) {
        const auto document = QJsonDocument::fromJson(bytes); const auto object = document.object();
        if (!document.isObject() || object.value("version") != 1 ||
            !object.value("categorized").isBool() || !object.value("property_help").isBool() ||
            !object.value("quick_connect").isBool() || !object.value("lock_toolbars").isBool() ||
            (object.contains("openh264") && !object.value("openh264").isBool()) ||
            // Earlier versions stored "show_panels" for the panel tab row that Qt ADS panels replaced; it is ignored.
            (object.contains("show_panels") && !object.value("show_panels").isBool()) ||
            (object.contains("command_as_control") && !object.value("command_as_control").isBool()) ||
            (object.contains("auto_update") && !object.value("auto_update").isBool()) ||
            (object.contains("remote_copy") && !object.value("remote_copy").isBool()) ||
            (object.contains("theme") && !QStringList{"system", "light", "dark"}.contains(object.value("theme").toString())) ||
            (object.contains("style") && !QStringList{"modern", "classic"}.contains(object.value("style").toString()))) {
            reply.result = {false, "Application preferences are invalid. The file was not changed.", {}}; return reply;
        }
        if (object.contains("password") || object.contains("passphrase")) {
            reply.result = {false, "Application preferences must not contain passwords. The file was not changed.", {}}; return reply;
        }
        // Settings this version does not know come from a newer one: they are ignored and kept on save.
        saved = object; saved.remove("show_panels");
        ConnectionDefaults defaults;
        if (object.contains("connection_defaults")) {
            const auto parsed = object.value("connection_defaults").isObject() ? ConnectionDefaults::parse(object.value("connection_defaults").toObject()) : std::nullopt;
            if (!parsed) { reply.result = {false, "Connection defaults are invalid. The file was not changed.", {}}; return reply; }
            defaults = *parsed;
        }
        if (!write) reply.values = {object.value("categorized").toBool(), object.value("property_help").toBool(), object.value("quick_connect").toBool(), object.value("lock_toolbars").toBool(), defaults, object.value("openh264").toBool(true),
            object.value("command_as_control").toBool(false), object.value("auto_update").toBool(true), object.value("theme").toString("light"), object.value("style").toString("classic"),
            object.value("remote_copy").toBool(false)};
    }
    if (write) {
        if (!QStringList{"system", "light", "dark"}.contains(values.theme)) { reply.result = {false, "The theme is invalid. The file was not changed.", {}}; return reply; }
        if (!QStringList{"modern", "classic"}.contains(values.style)) { reply.result = {false, "The style is invalid. The file was not changed.", {}}; return reply; }
        if (!ConnectionDefaults::parse(values.defaults.json())) { reply.result = {false, "Connection defaults are invalid. The file was not changed.", {}}; return reply; }
        const QJsonObject known{{"version", 1}, {"categorized", values.categorized},
            {"property_help", values.propertyHelp}, {"quick_connect", values.quickConnect}, {"lock_toolbars", values.lockToolbars},
            {"connection_defaults", values.defaults.json()}, {"openh264", values.openh264},
            {"command_as_control", values.commandAsControl}, {"auto_update", values.autoUpdate}, {"theme", values.theme}, {"style", values.style},
            {"remote_copy", values.remoteCopy}};
        for (auto it = known.begin(); it != known.end(); ++it) saved.insert(it.key(), it.value());
        const auto encoded = QJsonDocument(saved).toJson(QJsonDocument::Compact);
        if (bytes != encoded) reply.result = file.replace(encoded, 65536, "application preferences");
    }
    return reply;
}
}
ApplicationPreferences::ApplicationPreferences(QString path, QObject* parent) : QObject(parent), path_(std::move(path)) {}
ApplicationPreferences::~ApplicationPreferences() { if (worker_) { worker_->wait(); delete worker_; } }
void ApplicationPreferences::load(std::function<void(PreferenceReply)> complete) { run(false, {}, std::move(complete)); }
void ApplicationPreferences::save(PreferenceValues values, std::function<void(PreferenceReply)> complete) { run(true, values, std::move(complete)); }
void ApplicationPreferences::run(bool write, PreferenceValues values, std::function<void(PreferenceReply)> complete) {
    if (worker_) { complete({values, {false, "Application preferences are busy.", {}}}); return; }
    worker_ = QThread::create([this, write, values, complete = std::move(complete), path = path_]() mutable {
        auto reply = access(path, write, values);
        QMetaObject::invokeMethod(this, [this, reply = std::move(reply), complete = std::move(complete)]() mutable {
            worker_->wait(); delete worker_; worker_ = nullptr; complete(std::move(reply));
        }, Qt::QueuedConnection);
    });
    worker_->start();
}
