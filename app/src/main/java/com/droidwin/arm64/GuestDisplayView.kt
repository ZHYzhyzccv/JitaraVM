package com.droidwin.arm64

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.view.MotionEvent
import android.view.View
import kotlin.math.abs

/** 阶段 1 的触控输入预览面板；尚无 guest framebuffer，不能显示 Windows 桌面。 */
class GuestDisplayView(
    context: Context,
    private val onGesture: (description: String, x: Int, y: Int, buttons: Int) -> Unit
) : View(context) {
    private val backgroundPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xFFFFFFFF.toInt() }
    private val gridPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xFFE5E8EC.toInt(); strokeWidth = dp(1f) }
    private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xFF68727D.toInt(); textSize = dp(13f) }
    private val accentPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xFF68727D.toInt(); style = Paint.Style.STROKE; strokeWidth = dp(2f) }
    private var downX = 0f
    private var downY = 0f
    private var downTime = 0L
    private var pointerCountAtDown = 1
    private var moved = false

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        val bounds = RectF(0f, 0f, width.toFloat(), height.toFloat())
        canvas.drawRoundRect(bounds, dp(16f), dp(16f), backgroundPaint)
        val step = dp(24f)
        var x = 0f
        while (x < width) { canvas.drawLine(x, 0f, x, height.toFloat(), gridPaint); x += step }
        var y = 0f
        while (y < height) { canvas.drawLine(0f, y, width.toFloat(), y, gridPaint); y += step }
        canvas.drawRoundRect(dp(12f), dp(12f), width - dp(12f), height - dp(12f), dp(10f), dp(10f), accentPaint)
        canvas.drawText("GUEST DISPLAY · FRAMEBUFFER NOT CONNECTED", dp(18f), dp(34f), textPaint)
        canvas.drawText("阶段 1 测试画布", dp(18f), height / 2f, textPaint)
        canvas.drawText("当前显示的是输入预览，不是 Windows 桌面", dp(18f), height / 2f + dp(24f), textPaint)
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        val guestX = (event.x / width.coerceAtLeast(1) * 1280f).toInt().coerceIn(0, 1279)
        val guestY = (event.y / height.coerceAtLeast(1) * 720f).toInt().coerceIn(0, 719)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                downX = event.x; downY = event.y; downTime = event.eventTime
                pointerCountAtDown = event.pointerCount; moved = false
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                pointerCountAtDown = maxOf(pointerCountAtDown, event.pointerCount)
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (abs(event.x - downX) > dp(6f) || abs(event.y - downY) > dp(6f)) moved = true
                if (moved) onGesture("触控移动（输入模型预览）", guestX, guestY, 0)
                return true
            }
            MotionEvent.ACTION_UP -> {
                val duration = event.eventTime - downTime
                val rightClick = pointerCountAtDown >= 2
                val description = when {
                    rightClick -> "双指轻点 / 右键"
                    moved -> "单指拖动 / 光标移动"
                    duration < 500 -> "单指轻点 / 左键"
                    else -> "长按"
                }
                onGesture(description, guestX, guestY, if (rightClick) 2 else if (moved) 0 else 1)
                performClick()
                return true
            }
            MotionEvent.ACTION_CANCEL -> return true
        }
        return true
    }

    override fun performClick(): Boolean {
        super.performClick()
        return true
    }

    private fun dp(value: Float): Float = value * resources.displayMetrics.density
}
