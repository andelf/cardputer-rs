pub fn decode_pcm16_stereo_average(input: &[u8], output: &mut [i16]) -> usize {
    let mut count = 0;

    for frame in input.chunks_exact(4) {
        if count == output.len() {
            break;
        }

        let left = i16::from_le_bytes([frame[0], frame[1]]) as i32;
        let right = i16::from_le_bytes([frame[2], frame[3]]) as i32;
        output[count] = ((left + right) / 2) as i16;
        count += 1;
    }

    count
}
