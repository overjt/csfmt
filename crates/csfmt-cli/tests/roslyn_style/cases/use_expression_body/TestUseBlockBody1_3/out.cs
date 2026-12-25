class C
{
    static int Bar() { return 0; }

    public static implicit operator C(int i)
    {
        return Bar();
    }
}