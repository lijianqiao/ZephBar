//! 二阶阻尼弹簧物理积分器（驱动灵动岛弹性伸缩与 0% 静默休眠）
//!
//! 实现流程：
//! 1. 通过经典胡克定律与粘性阻尼模型 `a = -k * (x - target) - c * v` 推进位移和速度；
//! 2. 对异常大的帧间隔 `dt` 进行上限钳制（防切屏/休眠唤醒导致数值发散），并采用子步半隐式欧拉保持高刚度稳定；
//! 3. 一旦位置误差与速度同时低于收敛阈值，直接吸附到目标值并上报静止，供外层销毁刷新定时器回到 0.0% CPU。

/// 单通道二阶阻尼弹簧
#[derive(Debug, Clone, Copy)]
pub struct SpringValue {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub epsilon: f32,
}

impl SpringValue {
    pub const fn new(initial: f32, stiffness: f32, damping: f32, epsilon: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness,
            damping,
            epsilon,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// 推进一帧，返回是否仍处于运动中
    pub fn step(&mut self, dt_secs: f32) -> bool {
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        // 钳制异常大的帧间隔（如系统休眠唤醒、拖动阻塞），防止数值发散
        let clamped_dt = dt_secs.clamp(0.0, 0.05);
        if clamped_dt <= 0.0 {
            return true;
        }

        // 分两子步执行半隐式欧拉积分，兼顾高刚度与稳定性
        const SUBSTEPS: usize = 2;
        let sub_dt = clamped_dt / SUBSTEPS as f32;
        for _ in 0..SUBSTEPS {
            let displacement = self.value - self.target;
            let accel = -self.stiffness * displacement - self.damping * self.velocity;
            self.velocity += accel * sub_dt;
            self.value += self.velocity * sub_dt;
        }

        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }

    pub fn is_settled(&self) -> bool {
        (self.target - self.value).abs() <= self.epsilon
            && self.velocity.abs() <= self.epsilon * 4.0
    }
}

/// 灵动岛八通道组合弹簧（外壳宽/高/圆角/透明度 + 顶栏滑块 X + 选中白卡 Y/H + 键帽透明度）
#[derive(Debug, Clone, Copy)]
pub struct IslandSprings {
    pub width: SpringValue,
    pub height: SpringValue,
    pub corner_radius: SpringValue,
    pub opacity: SpringValue,
    /// 顶部模式磨砂轨道内纯白激活滑块的相对 X 坐标
    pub mode_slider_x: SpringValue,
    /// 候选列表纯白浮起选中卡片的纵坐标 Y 与展开高度 H
    pub sel_y: SpringValue,
    pub sel_h: SpringValue,
    /// 渐进式键帽淡入淡出透明度（0.0..=1.0）
    pub keycap_opacity: SpringValue,
}

impl IslandSprings {
    /// 创建默认灵动岛果冻回弹参数（略微欠阻尼带来轻盈弹性，但快速收敛不晃眼）
    pub const fn new_collapsed() -> Self {
        Self {
            width: SpringValue::new(180.0, 420.0, 35.0, 0.25),
            height: SpringValue::new(34.0, 420.0, 35.0, 0.25),
            corner_radius: SpringValue::new(17.0, 420.0, 35.0, 0.2),
            opacity: SpringValue::new(0.0, 360.0, 36.0, 0.005),
            mode_slider_x: SpringValue::new(0.0, 520.0, 42.0, 0.2),
            sel_y: SpringValue::new(0.0, 560.0, 44.0, 0.2),
            sel_h: SpringValue::new(56.0, 560.0, 44.0, 0.2),
            keycap_opacity: SpringValue::new(0.0, 320.0, 34.0, 0.008),
        }
    }

    pub fn set_targets(&mut self, width: f32, height: f32, corner_radius: f32, opacity: f32) {
        self.width.set_target(width);
        self.height.set_target(height);
        self.corner_radius.set_target(corner_radius);
        self.opacity.set_target(opacity);
    }

    pub fn snap_all(&mut self, width: f32, height: f32, corner_radius: f32, opacity: f32) {
        self.width.snap(width);
        self.height.snap(height);
        self.corner_radius.snap(corner_radius);
        self.opacity.snap(opacity);
        self.keycap_opacity.snap(0.0);
    }

    pub fn snap_mode_slider(&mut self, x: f32) {
        self.mode_slider_x.snap(x);
    }

    #[allow(dead_code)]
    pub fn snap_selection(&mut self, y: f32, h: f32) {
        self.sel_y.snap(y);
        self.sel_h.snap(h);
    }

    /// 检查是否仍有任一弹簧通道尚未收敛，用于按需唤醒动画定时器
    pub fn is_animating(&self) -> bool {
        !self.is_settled()
    }

    /// 步进所有通道，只要有任一通道仍在运动即返回 true；全静止后调用方即可销毁动画定时器
    pub fn step(&mut self, dt_secs: f32) -> bool {
        let w = self.width.step(dt_secs);
        let h = self.height.step(dt_secs);
        let r = self.corner_radius.step(dt_secs);
        let a = self.opacity.step(dt_secs);
        let m = self.mode_slider_x.step(dt_secs);
        let sy = self.sel_y.step(dt_secs);
        let sh = self.sel_h.step(dt_secs);
        let k = self.keycap_opacity.step(dt_secs);
        w || h || r || a || m || sy || sh || k
    }

    pub fn is_settled(&self) -> bool {
        self.width.is_settled()
            && self.height.is_settled()
            && self.corner_radius.is_settled()
            && self.opacity.is_settled()
            && self.mode_slider_x.is_settled()
            && self.sel_y.is_settled()
            && self.sel_h.is_settled()
            && self.keycap_opacity.is_settled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_should_converge_to_target_and_settle() {
        let mut s = SpringValue::new(0.0, 400.0, 34.0, 0.25);
        s.set_target(640.0);

        let mut active = true;
        for _ in 0..180 {
            active = s.step(1.0 / 60.0);
            if !active {
                break;
            }
        }

        assert!(!active);
        assert!(s.is_settled());
        assert_eq!(s.value, 640.0);
        assert_eq!(s.velocity, 0.0);
    }

    #[test]
    fn spring_should_clamp_large_dt_without_exploding() {
        let mut s = SpringValue::new(100.0, 450.0, 32.0, 0.25);
        s.set_target(640.0);

        // 模拟电脑睡眠唤醒后传入 5 秒超大帧间隔
        let _ = s.step(5.0);
        assert!(s.value.is_finite());
        assert!(s.value >= 0.0 && s.value < 1500.0);
    }

    #[test]
    fn island_springs_should_stop_animating_once_all_channels_settle() {
        let mut springs = IslandSprings::new_collapsed();
        springs.set_targets(640.0, 58.0, 24.0, 1.0);

        for _ in 0..240 {
            if !springs.step(1.0 / 60.0) {
                break;
            }
        }

        assert!(springs.is_settled());
        assert_eq!(springs.width.value, 640.0);
        assert_eq!(springs.opacity.value, 1.0);
    }

    #[test]
    fn extended_island_springs_should_settle_all_channels() {
        let mut springs = IslandSprings::new_collapsed();
        springs.set_targets(640.0, 296.0, 20.0, 1.0);
        springs.mode_slider_x.set_target(136.0);
        springs.sel_y.set_target(148.0);
        springs.sel_h.set_target(56.0);
        springs.keycap_opacity.set_target(1.0);

        let mut active = true;
        for _ in 0..240 {
            active = springs.step(1.0 / 60.0);
            if !active {
                break;
            }
        }

        assert!(!active);
        assert!(springs.is_settled());
        assert_eq!(springs.mode_slider_x.value, 136.0);
        assert_eq!(springs.sel_y.value, 148.0);
        assert_eq!(springs.sel_h.value, 56.0);
        assert_eq!(springs.keycap_opacity.value, 1.0);
    }
}
