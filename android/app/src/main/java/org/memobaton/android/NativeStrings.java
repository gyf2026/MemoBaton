package org.memobaton.android;

import android.content.Context;
import android.content.res.Configuration;
import android.content.res.Resources;

import java.util.Locale;

final class NativeStrings {
    private NativeStrings() {}

    static String language(Locale primary) {
        return "zh".equals(primary.getLanguage()) ? "zh" : "en";
    }

    static String systemLanguage() {
        return language(Resources.getSystem().getConfiguration().getLocales().get(0));
    }

    static String get(Context context, int id, Object... args) {
        // Android can select a secondary language or skip zh for a different script.
        String language = systemLanguage();
        if (!language.equals(context.getString(R.string.ui_language))) {
            Configuration override = new Configuration();
            override.setLocale("zh".equals(language) ? Locale.SIMPLIFIED_CHINESE : Locale.ENGLISH);
            context = context.createConfigurationContext(override);
        }
        return context.getString(id, args);
    }
}
