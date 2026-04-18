use embedded_hal::i2c::I2c;

pub const TCA8418_ADDRESS: u8 = 0x34;

const REG_CFG: u8 = 0x01;
const REG_INT_STAT: u8 = 0x02;
const REG_KEY_LCK_EC: u8 = 0x03;
const REG_KEY_EVENT_A: u8 = 0x04;
const REG_GPIO_INT_STAT_1: u8 = 0x11;
const REG_GPIO_INT_STAT_2: u8 = 0x12;
const REG_GPIO_INT_STAT_3: u8 = 0x13;
const REG_GPIO_INT_EN_1: u8 = 0x1A;
const REG_GPIO_INT_EN_2: u8 = 0x1B;
const REG_GPIO_INT_EN_3: u8 = 0x1C;
const REG_KP_GPIO_1: u8 = 0x1D;
const REG_KP_GPIO_2: u8 = 0x1E;
const REG_KP_GPIO_3: u8 = 0x1F;
const REG_GPI_EM_1: u8 = 0x20;
const REG_GPI_EM_2: u8 = 0x21;
const REG_GPI_EM_3: u8 = 0x22;
const REG_GPIO_DIR_1: u8 = 0x23;
const REG_GPIO_DIR_2: u8 = 0x24;
const REG_GPIO_DIR_3: u8 = 0x25;
const REG_GPIO_INT_LVL_1: u8 = 0x26;
const REG_GPIO_INT_LVL_2: u8 = 0x27;
const REG_GPIO_INT_LVL_3: u8 = 0x28;

const CFG_GPI_IEN: u8 = 0x02;
const CFG_KE_IEN: u8 = 0x01;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyPosition {
    pub row: u8,
    pub col: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpecialKey {
    Fn,
    Shift,
    Ctrl,
    Alt,
    Opt,
    Tab,
    Enter,
    Backspace,
    Esc,
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Char(char),
    Special(SpecialKey),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    pub pressed: bool,
    pub position: KeyPosition,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ModifierState {
    pub fn_key: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub opt: bool,
}

pub struct Tca8418Keyboard<I2C> {
    i2c: I2C,
    modifiers: ModifierState,
}

impl<I2C, E> Tca8418Keyboard<I2C>
where
    I2C: I2c<Error = E>,
{
    pub fn new(i2c: I2C) -> Self {
        Self::new_with_modifiers(i2c, ModifierState::default())
    }

    pub fn new_with_modifiers(i2c: I2C, modifiers: ModifierState) -> Self {
        Self {
            i2c,
            modifiers,
        }
    }

    pub fn init(&mut self) -> Result<(), E> {
        self.write_reg(REG_GPIO_DIR_1, 0x00)?;
        self.write_reg(REG_GPIO_DIR_2, 0x00)?;
        self.write_reg(REG_GPIO_DIR_3, 0x00)?;

        self.write_reg(REG_GPI_EM_1, 0xFF)?;
        self.write_reg(REG_GPI_EM_2, 0xFF)?;
        self.write_reg(REG_GPI_EM_3, 0xFF)?;

        self.write_reg(REG_GPIO_INT_LVL_1, 0x00)?;
        self.write_reg(REG_GPIO_INT_LVL_2, 0x00)?;
        self.write_reg(REG_GPIO_INT_LVL_3, 0x00)?;

        self.write_reg(REG_GPIO_INT_EN_1, 0xFF)?;
        self.write_reg(REG_GPIO_INT_EN_2, 0xFF)?;
        self.write_reg(REG_GPIO_INT_EN_3, 0xFF)?;

        self.configure_matrix(7, 8)?;
        self.flush()?;

        let cfg = self.read_reg(REG_CFG)? | CFG_GPI_IEN | CFG_KE_IEN;
        self.write_reg(REG_CFG, cfg)?;

        Ok(())
    }

    pub fn new_and_init(i2c: I2C) -> Result<Self, E> {
        let mut keyboard = Self::new(i2c);
        keyboard.init()?;
        keyboard.drain_events()?;
        Ok(keyboard)
    }

    pub fn release(self) -> I2C {
        self.i2c
    }

    pub fn release_with_modifiers(self) -> (I2C, ModifierState) {
        (self.i2c, self.modifiers)
    }

    pub fn modifiers(&self) -> ModifierState {
        self.modifiers
    }

    pub fn poll_event(&mut self) -> Result<Option<KeyEvent>, E> {
        let available = self.read_reg(REG_KEY_LCK_EC)? & 0x0F;
        if available == 0 {
            return Ok(None);
        }

        let event_raw = self.read_reg(REG_KEY_EVENT_A)?;
        if event_raw == 0 {
            return Ok(None);
        }

        let event = self.decode_event(event_raw);
        self.write_reg(REG_INT_STAT, 0x01)?;

        Ok(Some(event))
    }

    pub fn drain_events(&mut self) -> Result<(), E> {
        while self.poll_event()?.is_some() {}
        Ok(())
    }

    fn configure_matrix(&mut self, rows: u8, columns: u8) -> Result<(), E> {
        let mut row_mask = 0u8;
        for _ in 0..rows {
            row_mask = (row_mask << 1) | 1;
        }
        self.write_reg(REG_KP_GPIO_1, row_mask)?;

        let mut col_mask = 0u8;
        let cols_in_reg2 = columns.min(8);
        for _ in 0..cols_in_reg2 {
            col_mask = (col_mask << 1) | 1;
        }
        self.write_reg(REG_KP_GPIO_2, col_mask)?;

        let reg3 = match columns {
            0..=8 => 0x00,
            9 => 0x01,
            _ => 0x03,
        };
        self.write_reg(REG_KP_GPIO_3, reg3)?;

        Ok(())
    }

    fn flush(&mut self) -> Result<(), E> {
        while self.read_reg(REG_KEY_EVENT_A)? != 0 {}
        let _ = self.read_reg(REG_GPIO_INT_STAT_1)?;
        let _ = self.read_reg(REG_GPIO_INT_STAT_2)?;
        let _ = self.read_reg(REG_GPIO_INT_STAT_3)?;
        self.write_reg(REG_INT_STAT, 0x03)?;
        Ok(())
    }

    fn decode_event(&mut self, raw: u8) -> KeyEvent {
        let pressed = (raw & 0x80) != 0;
        let mut buffer = (raw & 0x7F) as u16;
        buffer = buffer.saturating_sub(1);

        let key = KeyPosition {
            row: (buffer / 10) as u8,
            col: (buffer % 10) as u8,
        };
        let position = remap_position(key);
        let decoded = decode_key(position, self.modifiers);

        if let Key::Special(special) = decoded {
            match special {
                SpecialKey::Fn => self.modifiers.fn_key = pressed,
                SpecialKey::Shift => self.modifiers.shift = pressed,
                SpecialKey::Ctrl => self.modifiers.ctrl = pressed,
                SpecialKey::Alt => self.modifiers.alt = pressed,
                SpecialKey::Opt => self.modifiers.opt = pressed,
                _ => {}
            }
        }

        KeyEvent {
            key: decoded,
            pressed,
            position,
        }
    }

    fn read_reg(&mut self, reg: u8) -> Result<u8, E> {
        let mut buf = [0u8; 1];
        self.i2c.write_read(TCA8418_ADDRESS, &[reg], &mut buf)?;
        Ok(buf[0])
    }

    fn write_reg(&mut self, reg: u8, value: u8) -> Result<(), E> {
        self.i2c.write(TCA8418_ADDRESS, &[reg, value])
    }
}

fn remap_position(raw: KeyPosition) -> KeyPosition {
    let mut col = raw.row * 2;
    if raw.col > 3 {
        col += 1;
    }

    let row = (raw.col + 4) % 4;

    KeyPosition { row, col }
}

fn decode_key(position: KeyPosition, modifiers: ModifierState) -> Key {
    if modifiers.fn_key {
        match (position.row, position.col) {
            (0, 0) => return Key::Special(SpecialKey::Esc),
            (2, 11) => return Key::Special(SpecialKey::Up),
            (3, 10) => return Key::Special(SpecialKey::Left),
            (3, 11) => return Key::Special(SpecialKey::Down),
            (3, 12) => return Key::Special(SpecialKey::Right),
            _ => {}
        }
    }

    let shifted = modifiers.shift;
    match (position.row, position.col) {
        (0, 0) => Key::Char(if shifted { '~' } else { '`' }),
        (0, 1) => Key::Char(if shifted { '!' } else { '1' }),
        (0, 2) => Key::Char(if shifted { '@' } else { '2' }),
        (0, 3) => Key::Char(if shifted { '#' } else { '3' }),
        (0, 4) => Key::Char(if shifted { '$' } else { '4' }),
        (0, 5) => Key::Char(if shifted { '%' } else { '5' }),
        (0, 6) => Key::Char(if shifted { '^' } else { '6' }),
        (0, 7) => Key::Char(if shifted { '&' } else { '7' }),
        (0, 8) => Key::Char(if shifted { '*' } else { '8' }),
        (0, 9) => Key::Char(if shifted { '(' } else { '9' }),
        (0, 10) => Key::Char(if shifted { ')' } else { '0' }),
        (0, 11) => Key::Char(if shifted { '_' } else { '-' }),
        (0, 12) => Key::Char(if shifted { '+' } else { '=' }),
        (0, 13) => Key::Special(SpecialKey::Backspace),
        (1, 0) => Key::Special(SpecialKey::Tab),
        (1, 1) => Key::Char(if shifted { 'Q' } else { 'q' }),
        (1, 2) => Key::Char(if shifted { 'W' } else { 'w' }),
        (1, 3) => Key::Char(if shifted { 'E' } else { 'e' }),
        (1, 4) => Key::Char(if shifted { 'R' } else { 'r' }),
        (1, 5) => Key::Char(if shifted { 'T' } else { 't' }),
        (1, 6) => Key::Char(if shifted { 'Y' } else { 'y' }),
        (1, 7) => Key::Char(if shifted { 'U' } else { 'u' }),
        (1, 8) => Key::Char(if shifted { 'I' } else { 'i' }),
        (1, 9) => Key::Char(if shifted { 'O' } else { 'o' }),
        (1, 10) => Key::Char(if shifted { 'P' } else { 'p' }),
        (1, 11) => Key::Char(if shifted { '{' } else { '[' }),
        (1, 12) => Key::Char(if shifted { '}' } else { ']' }),
        (1, 13) => Key::Char(if shifted { '|' } else { '\\' }),
        (2, 0) => Key::Special(SpecialKey::Fn),
        (2, 1) => Key::Special(SpecialKey::Shift),
        (2, 2) => Key::Char(if shifted { 'A' } else { 'a' }),
        (2, 3) => Key::Char(if shifted { 'S' } else { 's' }),
        (2, 4) => Key::Char(if shifted { 'D' } else { 'd' }),
        (2, 5) => Key::Char(if shifted { 'F' } else { 'f' }),
        (2, 6) => Key::Char(if shifted { 'G' } else { 'g' }),
        (2, 7) => Key::Char(if shifted { 'H' } else { 'h' }),
        (2, 8) => Key::Char(if shifted { 'J' } else { 'j' }),
        (2, 9) => Key::Char(if shifted { 'K' } else { 'k' }),
        (2, 10) => Key::Char(if shifted { 'L' } else { 'l' }),
        (2, 11) => Key::Char(if shifted { ':' } else { ';' }),
        (2, 12) => Key::Char(if shifted { '"' } else { '\'' }),
        (2, 13) => Key::Special(SpecialKey::Enter),
        (3, 0) => Key::Special(SpecialKey::Ctrl),
        (3, 1) => Key::Special(SpecialKey::Opt),
        (3, 2) => Key::Special(SpecialKey::Alt),
        (3, 3) => Key::Char(if shifted { 'Z' } else { 'z' }),
        (3, 4) => Key::Char(if shifted { 'X' } else { 'x' }),
        (3, 5) => Key::Char(if shifted { 'C' } else { 'c' }),
        (3, 6) => Key::Char(if shifted { 'V' } else { 'v' }),
        (3, 7) => Key::Char(if shifted { 'B' } else { 'b' }),
        (3, 8) => Key::Char(if shifted { 'N' } else { 'n' }),
        (3, 9) => Key::Char(if shifted { 'M' } else { 'm' }),
        (3, 10) => Key::Char(if shifted { '<' } else { ',' }),
        (3, 11) => Key::Char(if shifted { '>' } else { '.' }),
        (3, 12) => Key::Char(if shifted { '?' } else { '/' }),
        (3, 13) => Key::Char(' '),
        _ => Key::Char('?'),
    }
}
