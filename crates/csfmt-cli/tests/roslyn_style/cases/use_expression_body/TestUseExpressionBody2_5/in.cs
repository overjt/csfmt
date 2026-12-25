class C
{
    private static C Bar() { return new C(); }

    public static C operator +(C c1, C c2)
    {
        return Bar();
    }
}