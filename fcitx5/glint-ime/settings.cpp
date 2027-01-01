#include <QtWidgets>
#include <QtDBus>
#include <sys/stat.h>

namespace {
QJsonObject backend(const QString &action, const QJsonObject &data = {}) {
    QProcess proc;
    proc.start(QCoreApplication::applicationDirPath() + "/glint", {"settings-data", action});
    if (!proc.waitForStarted()) throw proc.errorString();
    if (!data.isEmpty()) proc.write(QJsonDocument(data).toJson(QJsonDocument::Compact));
    proc.closeWriteChannel();
    if (!proc.waitForFinished() || proc.exitStatus() != QProcess::NormalExit)
        throw QString("設定ツールの実行に失敗しました。");
    if (proc.exitCode()) throw QString::fromUtf8(proc.readAllStandardError()).trimmed();
    if (action == "save") return {};
    auto result = QJsonDocument::fromJson(proc.readAllStandardOutput()).object();
    if (!result.contains("revision")) throw QString("設定を読み込めません。");
    return result;
}

QDBusInterface controller() {
    return QDBusInterface("org.fcitx.Fcitx5", "/controller", "org.fcitx.Fcitx.Controller1");
}
const QString classicUI = "fcitx://config/addon/classicui";

QVariantMap panelConfig() {
    QDBusReply<QDBusVariant> reply = controller().call("GetConfig", classicUI);
    if (!reply.isValid()) return {};
    return qdbus_cast<QVariantMap>(reply.value().variant());
}

void applyTheme(const QString &id) {
    auto options = panelConfig();
    if (options.isEmpty()) throw QString("Fcitx 5 の候補ウィンドウに接続できません。");
    options["Theme"] = id;
    options["UseDarkTheme"] = "False";
    QDBusReply<void> reply = controller().call("SetConfig", classicUI,
        QVariant::fromValue(QDBusVariant(options)));
    if (!reply.isValid()) throw reply.error().message();
}

class Settings : public QDialog {
    QJsonObject data = backend("read");
    QTabWidget *tabs = new QTabWidget;
    QComboBox *theme = new QComboBox;
    QTableWidget *words = new QTableWidget(0, 2);
    QLineEdit *keys = new QLineEdit;
    QMap<QString, QSpinBox *> numbers;
    QMap<QString, QCheckBox *> checks;

    QFormLayout *page(const QString &title) {
        auto widget = new QWidget;
        auto form = new QFormLayout(widget);
        form->setContentsMargins(22, 22, 22, 22);
        form->setSpacing(14);
        form->setFieldGrowthPolicy(QFormLayout::AllNonFixedFieldsGrow);
        tabs->addTab(widget, title);
        return form;
    }

    QSpinBox *number(QFormLayout *form, QString label, QString key, int min, int max, QString unit = {}) {
        auto spin = new QSpinBox;
        spin->setRange(min, max);
        spin->setSuffix(unit);
        spin->setValue(qRound(data[key].toDouble() * (key == "theme.glow_intensity" ? 100 : 1)));
        spin->setMaximumWidth(180);
        form->addRow(label, spin);
        numbers[key] = spin;
        return spin;
    }

    QCheckBox *check(QFormLayout *form, QString label, QString key) {
        auto box = new QCheckBox(label);
        box->setChecked(data[key].toBool());
        form->addRow(box);
        checks[key] = box;
        return box;
    }

    void conversion() {
        auto form = page("入力と変換");
        auto limit = number(form, "変換候補の上限", "conversion.max_candidates", 1, 16, " 件");
        auto count = number(form, "入力中の候補", "conversion.preview_count", 0, 8, " 件");
        count->setSpecialValueText("表示しない");
        auto delay = number(form, "候補を出すまでの時間", "conversion.preview_delay_ms", 10, 500, " ms");
        delay->setSingleStep(10);
        auto sync = [=] {
            count->setMaximum(qMin(8, limit->value()));
            delay->setEnabled(count->value() > 0);
        };
        connect(limit, &QSpinBox::valueChanged, this, sync);
        connect(count, &QSpinBox::valueChanged, this, sync);
        sync();
        number(form, "変換に使う直前の文字数", "conversion.context_chars", 0, 200, " 文字");
        number(form, "変換のタイムアウト", "conversion.deadline_ms", 10, 10000, " ms");
        QStringList shortcuts;
        for (auto v : data["keys.switch_keys"].toArray()) shortcuts << v.toString();
        keys->setText(shortcuts.join(", "));
        keys->setPlaceholderText("Shift+Space, Ctrl+Space");
        form->addRow("日本語と直接入力の切替", keys);
        form->addRow(new QLabel("複数のキーは半角カンマで区切ります。"));
        auto history = check(form, "確定した単語の履歴をこの端末に保存する", "history.enabled");
        auto size = number(form, "履歴の上限", "history.max_entries", 1, 100000, " 件");
        size->setEnabled(history->isChecked());
        connect(history, &QCheckBox::toggled, size, &QWidget::setEnabled);
    }

    void appearance() {
        auto form = page("外観と動き");
        const auto options = panelConfig();
        auto current = options.value("Theme").toString();
        theme->addItem(current.isEmpty() ? "変更しない" : "現在の設定を維持（" + current + "）", "");
        theme->addItem("Glint  ライト", "glint-breeze-light");
        theme->addItem("Glint  ダーク", "glint-breeze-dark");
        theme->addItem("Glint  桜", "glint-sakura");
        theme->addItem("Glint  琥珀", "glint-ember");
        for (auto dir : QStandardPaths::locateAll(QStandardPaths::GenericDataLocation,
                                                "fcitx5/themes", QStandardPaths::LocateDirectory)) {
            for (auto id : QDir(dir).entryList(QDir::Dirs | QDir::NoDotAndDotDot))
                if (theme->findData(id) < 0 && QFileInfo::exists(dir + "/" + id + "/theme.conf"))
                    theme->addItem(id, id);
        }
        theme->setEnabled(!current.isEmpty());
        form->addRow("候補ウィンドウ", theme);
        auto note = new QLabel(current.isEmpty() ? "テーマ変更には Fcitx 5 の Classic UI が必要です。" :
            "テーマを選ぶと Mozc を含む Fcitx 5 全体に適用され、明暗の自動切替がオフになります。");
        note->setWordWrap(true);
        form->addRow(note);
        auto glow = check(form, "候補の選択時に光をフェードさせる（Wayland 独自表示）", "theme.glow_enabled");
        auto duration = number(form, "アニメーションの長さ", "theme.glow_duration_ms", 120, 180, " ms");
        auto strength = number(form, "ハイライトの強さ", "theme.glow_intensity", 0, 35, " %");
        auto reduce = check(form, "動きを抑える（アニメーションを停止）", "theme.reduce_motion");
        auto sync = [=] {
            glow->setEnabled(!reduce->isChecked());
            duration->setEnabled(glow->isChecked() && !reduce->isChecked());
            strength->setEnabled(duration->isEnabled());
        };
        connect(glow, &QCheckBox::toggled, this, sync);
        connect(reduce, &QCheckBox::toggled, this, sync);
        sync();
    }

    void appendWord(QJsonObject entry) {
        int row = words->rowCount();
        words->insertRow(row);
        words->setItem(row, 0, new QTableWidgetItem(entry["reading"].toString()));
        words->setItem(row, 1, new QTableWidgetItem(entry["surface"].toString()));
        words->item(row, 0)->setData(Qt::UserRole, entry);
    }

    void dictionary() {
        auto form = page("ユーザー辞書");
        form->addRow(new QLabel("読みが一致した単語を変換候補の先頭に表示します。"));
        words->setHorizontalHeaderLabels({"よみ（ひらがな）", "単語"});
        words->horizontalHeader()->setSectionResizeMode(QHeaderView::Stretch);
        words->setSelectionBehavior(QAbstractItemView::SelectRows);
        words->setSelectionMode(QAbstractItemView::SingleSelection);
        words->setAlternatingRowColors(true);
        for (auto word : data["words"].toArray()) appendWord(word.toObject());
        form->addRow(words);
        auto buttons = new QHBoxLayout;
        auto add = new QPushButton("単語を追加");
        auto remove = new QPushButton("選択行を削除");
        remove->setEnabled(false);
        connect(words, &QTableWidget::itemSelectionChanged, this, [this, remove] {
            remove->setEnabled(!words->selectedItems().isEmpty());
        });
        add->setAutoDefault(false);
        remove->setAutoDefault(false);
        buttons->addWidget(add);
        buttons->addWidget(remove);
        buttons->addStretch();
        form->addRow(buttons);
        connect(add, &QPushButton::clicked, this, [this] {
            appendWord({{"pos","名詞"}, {"cost",0}, {"source","user"}, {"license","private"},
                        {"pack_id","user"}, {"pack_version","user"}});
            words->setCurrentCell(words->rowCount()-1, 0);
            words->editItem(words->currentItem());
        });
        connect(remove, &QPushButton::clicked, this, [this] { words->removeRow(words->currentRow()); });
    }

    void save() {
        auto out = data;
        for (auto [key, box] : checks.asKeyValueRange()) out[key] = box->isChecked();
        for (auto [key, spin] : numbers.asKeyValueRange())
            out[key] = key == "theme.glow_intensity" ? spin->value()/100.0 : spin->value();
        QJsonArray shortcuts;
        for (const auto &key : keys->text().split(','))
            if (!key.trimmed().isEmpty()) shortcuts.append(key.trimmed());
        out["keys.switch_keys"] = shortcuts;
        QJsonArray rows;
        for (int i = 0; i < words->rowCount(); i++) {
            auto entry = words->item(i, 0)->data(Qt::UserRole).toJsonObject();
            auto reading = words->item(i, 0)->text().trimmed();
            auto surface = words->item(i, 1)->text().trimmed();
            if (reading.isEmpty() || surface.isEmpty()) {
                tabs->setCurrentIndex(2);
                words->setCurrentCell(i, reading.isEmpty() ? 0 : 1);
                throw QString("辞書の %1 行目に読みと単語を入力してください。").arg(i+1);
            }
            static const QRegularExpression kana("^[ぁ-ゖゝゞァ-ヶー]+$");
            if (reading != entry["reading"].toString() && !kana.match(reading).hasMatch()) {
                tabs->setCurrentIndex(2);
                words->setCurrentCell(i, 0);
                throw QString("辞書の %1 行目の読みをかなで入力してください。").arg(i+1);
            }
            entry["reading"] = reading;
            entry["surface"] = surface;
            rows.append(entry);
        }
        out["words"] = rows;
        const auto id = theme->currentData().toString();
        if (!id.isEmpty()) {
            const bool preset = theme->currentIndex() <= 4;
            out["theme.id"] = preset ? id : "auto";
            if (preset) out["export"] = id;
        }
        backend("save", out);
        if (!id.isEmpty()) {
            try { applyTheme(id); }
            catch (const QString &e) { QMessageBox::warning(this, "設定は保存済みです", "テーマの適用に失敗しました。\n" + e); }
        }
        accept();
    }

public:
    Settings() {
        setWindowTitle("Glint IME 設定");
        setWindowIcon(QIcon::fromTheme("input-keyboard"));
        auto layout = new QVBoxLayout(this);
        layout->setContentsMargins(16, 16, 16, 16);
        layout->setSpacing(14);
        layout->addWidget(tabs);
        conversion();
        appearance();
        dictionary();
        auto actions = new QDialogButtonBox;
        auto saveButton = actions->addButton("保存", QDialogButtonBox::AcceptRole);
        actions->addButton("キャンセル", QDialogButtonBox::RejectRole);
        saveButton->setDefault(true);
        connect(actions, &QDialogButtonBox::accepted, this, [this] {
            try { save(); }
            catch (const QString &e) { QMessageBox::warning(this, "保存できません", e); }
        });
        connect(actions, &QDialogButtonBox::rejected, this, &QDialog::reject);
        layout->addWidget(actions);
        resize(560, 480);
    }
};
}

int main(int argc, char **argv) {
    // Private settings and dictionary files, including atomic replacements.
    umask(0077);
    QApplication app(argc, argv);
    try {
        Settings settings;
        settings.exec();
        return 0;
    } catch (const QString &e) {
        QMessageBox::critical(nullptr, "Glint IME 設定", e);
        return 1;
    }
}
