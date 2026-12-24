package io.github.irori_org.app

import android.app.Activity
import android.content.res.Configuration
import android.view.View
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

/** Android draws apps under its bars, the camera cutout and the keyboard; this keeps [view] out. */
fun keepClearOfSystemBars(view: View) {
    ViewCompat.setOnApplyWindowInsetsListener(view) { padded, insets ->
        val taken = insets.getInsets(
            WindowInsetsCompat.Type.systemBars() or
                WindowInsetsCompat.Type.displayCutout() or
                WindowInsetsCompat.Type.ime(),
        )
        padded.setPadding(taken.left, taken.top, taken.right, taken.bottom)
        WindowInsetsCompat.CONSUMED
    }
}

/** Dark icons in the bars over the light background, and light ones over the dark one. */
fun matchBarsToTheme(activity: Activity, root: View) {
    val night = activity.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
    WindowCompat.getInsetsController(activity.window, root).apply {
        isAppearanceLightStatusBars = night != Configuration.UI_MODE_NIGHT_YES
        isAppearanceLightNavigationBars = isAppearanceLightStatusBars
    }
}
