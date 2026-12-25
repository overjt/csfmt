class C
{
    int data;

    public C(int data)
    {
        this.data = data;
    }

    public static C operator +(C left, int right)
    {
        return new C(left.data + right);
    }

    void M()
    {
        var c = new C(0);
        c = c + 1;
    }
}